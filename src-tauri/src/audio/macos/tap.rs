//! One Core Audio process tap: the sound of one app's processes (DESIGN.md §5.1).
//!
//! The tap is a stereo mixdown of the app's process objects, unmuted, so the user still
//! hears the app. A tap can only be read through an aggregate device, so each tap gets a
//! private aggregate device with the tap as its only member: no real device is in it, so
//! the IOProc has no input but the tap. (Apple's sample adds the default output device as
//! a sub-device for its clock. A headset's microphone is an input stream of that device,
//! so that would put a microphone in the aggregate: hard constraint 1.) With no device in
//! it, the tap is not tied to one output device either, so it should follow the app when
//! the user switches to headphones. The watcher makes a new tap if the rate changes or the
//! IO stops while the app plays.
//!
//! Seen on macOS 26: a tap made while its app is silent runs no IO cycles, so the watcher
//! makes a tap only for an app that plays. Once running, the IO runs on when the app
//! stops playing and starts again.
//!
//! The IOProc runs on Core Audio's real-time thread. It downmixes to mono, resamples to
//! 16 kHz and pushes into the queue that the mixer drains. It never allocates, locks or
//! blocks.

use std::ffi::{c_void, CStr};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use objc2::rc::Retained;
use objc2::AnyThread;
use objc2_core_audio::{
    kAudioAggregateDeviceIsPrivateKey, kAudioAggregateDeviceIsStackedKey,
    kAudioAggregateDeviceNameKey, kAudioAggregateDeviceTapAutoStartKey,
    kAudioAggregateDeviceTapListKey, kAudioAggregateDeviceUIDKey,
    kAudioDevicePropertyNominalSampleRate, kAudioSubTapUIDKey, AudioDeviceCreateIOProcID,
    AudioDeviceDestroyIOProcID, AudioDeviceIOProcID, AudioDeviceStart, AudioDeviceStop,
    AudioHardwareCreateAggregateDevice, AudioHardwareDestroyAggregateDevice, AudioObjectID,
    CATapDescription, CATapMuteBehavior,
};
use objc2_core_audio_types::{AudioBuffer, AudioBufferList, AudioTimeStamp};
use objc2_core_foundation::{CFArray, CFBoolean, CFDictionary, CFRetained, CFString, CFType};
use objc2_foundation::{NSArray, NSNumber, NSString, NSUUID};
use ringbuf::traits::{Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};

use super::ca::{self, check};
use super::resample::Resampler;
use crate::audio::SAMPLE_RATE;

type CreateTap = unsafe extern "C-unwind" fn(*const CATapDescription, *mut AudioObjectID) -> i32;
type DestroyTap = unsafe extern "C-unwind" fn(AudioObjectID) -> i32;

/// The two process-tap functions, which arrived in macOS 14.2.
struct TapFns {
    create: CreateTap,
    destroy: DestroyTap,
}

/// Looks the tap functions up when Tune first needs them, instead of linking them. A
/// linked symbol that the system lacks stops the app in the loader on macOS 14.1 and
/// older, before `unsupported()` can say why. `None` on such a Mac.
fn tap_fns() -> Option<&'static TapFns> {
    static FNS: std::sync::OnceLock<Option<TapFns>> = std::sync::OnceLock::new();
    FNS.get_or_init(|| {
        // SAFETY: dlsym on the CoreAudio framework, which Tune links, so its symbols are
        // in the default search. The signatures are those of AudioHardware.h.
        unsafe {
            let create = libc::dlsym(
                libc::RTLD_DEFAULT,
                c"AudioHardwareCreateProcessTap".as_ptr(),
            );
            let destroy = libc::dlsym(
                libc::RTLD_DEFAULT,
                c"AudioHardwareDestroyProcessTap".as_ptr(),
            );
            (!create.is_null() && !destroy.is_null()).then(|| TapFns {
                create: std::mem::transmute::<*mut c_void, CreateTap>(create),
                destroy: std::mem::transmute::<*mut c_void, DestroyTap>(destroy),
            })
        }
    })
    .as_ref()
}

/// Queue between the IOProc and the mixer: 2 s, drained every 50 ms.
const QUEUE: usize = SAMPLE_RATE as usize * 2;

/// What the IOProc reports to the watcher.
#[derive(Default)]
pub struct Health {
    /// IO cycles so far.
    pub cycles: AtomicU64,
    /// A sample that is not exactly zero arrived. Without the system audio recording
    /// permission, a tap delivers only zeros.
    pub heard: AtomicBool,
}

/// Everything the IOProc touches. Boxed, so its address stays put while Core Audio has it.
struct State {
    resampler: Resampler,
    prod: HeapProd<f32>,
    health: Arc<Health>,
}

pub struct Tap {
    /// The app, as `AppInfo::exe`.
    pub app: String,
    /// The process objects in the tap, sorted.
    pub objects: Vec<AudioObjectID>,
    /// The aggregate device's sample rate when the tap started.
    pub rate: f64,
    pub cons: HeapCons<f32>,
    pub health: Arc<Health>,
    pub started: Instant,
    tap: AudioObjectID,
    device: AudioObjectID,
    proc_id: AudioDeviceIOProcID,
    state: *mut State,
}

// SAFETY: the raw IDs are plain numbers, and `state` is only freed in `drop`, after Core
// Audio has stopped calling the IOProc. The watcher thread owns the tap.
unsafe impl Send for Tap {}

impl Tap {
    /// Taps `objects` (the process objects of `app`) and starts the IOProc.
    pub fn start(app: &str, objects: Vec<AudioObjectID>) -> ca::Result<Self> {
        let mut tap = Self {
            app: app.to_string(),
            objects,
            rate: 0.0,
            cons: HeapRb::new(1).split().1,
            health: Arc::new(Health::default()),
            started: Instant::now(),
            tap: 0,
            device: 0,
            proc_id: None,
            state: std::ptr::null_mut(),
        };
        // On an error, dropping `tap` releases whatever was made so far.
        let uuid = tap.create_tap()?;
        tap.create_device(&uuid)?;
        tap.rate = ca::get::<f64>(tap.device, kAudioDevicePropertyNominalSampleRate)?;
        if !(8_000.0..=768_000.0).contains(&tap.rate) || tap.rate.fract() != 0.0 {
            // The status is the rate in Hz.
            return Err(ca::Error {
                what: "the tap's sample rate check",
                status: tap.rate as i32,
            });
        }

        let (prod, cons) = HeapRb::<f32>::new(QUEUE).split();
        tap.cons = cons;
        let state = Box::new(State {
            resampler: Resampler::new(tap.rate as u32, SAMPLE_RATE),
            prod,
            health: tap.health.clone(),
        });
        tap.state = Box::into_raw(state);
        let mut proc_id: AudioDeviceIOProcID = None;
        // SAFETY: `io_proc` matches AudioDeviceIOProc, and `state` lives until `drop`
        // has destroyed the IOProc.
        let status = unsafe {
            AudioDeviceCreateIOProcID(
                tap.device,
                Some(io_proc),
                tap.state.cast(),
                NonNull::from(&mut proc_id),
            )
        };
        check("AudioDeviceCreateIOProcID", status)?;
        tap.proc_id = proc_id;
        // SAFETY: the device and the IOProc were made above.
        check("AudioDeviceStart", unsafe {
            AudioDeviceStart(tap.device, tap.proc_id)
        })?;
        Ok(tap)
    }

    /// The aggregate device now runs at a different rate (the user picked a different
    /// output rate or device), or it's gone. The resampler is for the old rate.
    pub fn rate_changed(&self) -> bool {
        ca::get::<f64>(self.device, kAudioDevicePropertyNominalSampleRate)
            .map_or(true, |rate| rate != self.rate)
    }

    /// Makes the process tap. Returns its UUID, which the aggregate device names it by.
    fn create_tap(&mut self) -> ca::Result<Retained<NSString>> {
        let ids: Vec<Retained<NSNumber>> =
            self.objects.iter().map(|&o| NSNumber::new_u32(o)).collect();
        let ids = NSArray::from_retained_slice(&ids);
        let uuid = NSUUID::new();
        // SAFETY: plain Objective-C calls on an object we own.
        let desc = unsafe {
            let desc =
                CATapDescription::initStereoMixdownOfProcesses(CATapDescription::alloc(), &ids);
            desc.setName(&NSString::from_str(&format!("Tune {}", self.app)));
            desc.setUUID(&uuid);
            // Only Tune sees the tap, and the app keeps playing to its speakers.
            desc.setPrivate(true);
            desc.setMuteBehavior(CATapMuteBehavior::Unmuted);
            desc
        };
        let Some(fns) = tap_fns() else {
            return Err(ca::Error {
                what: "AudioHardwareCreateProcessTap (macOS 14.2) lookup",
                status: -1,
            });
        };
        let mut id: AudioObjectID = 0;
        // SAFETY: `desc` is a valid tap description, and `id` receives the new tap.
        let status = unsafe { (fns.create)(&*desc, &mut id) };
        check("AudioHardwareCreateProcessTap", status)?;
        self.tap = id;
        Ok(uuid.UUIDString())
    }

    /// Makes the private aggregate device whose only member is the tap.
    fn create_device(&mut self, uuid: &NSString) -> ca::Result<()> {
        let key = |k: &CStr| CFString::from_str(&k.to_string_lossy());
        let tap_uid = CFString::from_str(&uuid.to_string());
        let sub_tap =
            CFDictionary::<CFString, CFType>::from_slices(&[&key(kAudioSubTapUIDKey)], &[&tap_uid]);
        let taps = CFArray::from_retained_objects(&[sub_tap]);
        let name = CFString::from_str("Tune tap");
        let uid = CFString::from_str(&format!("tune-tap-{uuid}"));
        let (yes, no) = (CFBoolean::new(true), CFBoolean::new(false));
        let keys: Vec<CFRetained<CFString>> = [
            kAudioAggregateDeviceNameKey,
            kAudioAggregateDeviceUIDKey,
            kAudioAggregateDeviceIsPrivateKey,
            kAudioAggregateDeviceIsStackedKey,
            kAudioAggregateDeviceTapAutoStartKey,
            kAudioAggregateDeviceTapListKey,
        ]
        .map(key)
        .into();
        let values: [&CFType; 6] = [&name, &uid, yes, no, yes, &taps];
        let keys: Vec<&CFString> = keys.iter().map(|k| &**k).collect();
        let desc = CFDictionary::<CFString, CFType>::from_slices(&keys, &values);
        let mut id: AudioObjectID = 0;
        // SAFETY: `desc` is a CFDictionary of the documented keys, and `id` receives the
        // new device.
        let status =
            unsafe { AudioHardwareCreateAggregateDevice(desc.as_opaque(), NonNull::from(&mut id)) };
        check("AudioHardwareCreateAggregateDevice", status)?;
        self.device = id;
        Ok(())
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        // SAFETY: each object was made by `start` and is released once, in this order:
        // the IOProc, then the device, then the tap. AudioDeviceStop on a thread other than
        // the IO thread returns once the IOProc has run for the last time, so `state` is
        // free to go after it.
        let mut results = Vec::new();
        unsafe {
            if self.proc_id.is_some() {
                results.push(check(
                    "AudioDeviceStop",
                    AudioDeviceStop(self.device, self.proc_id),
                ));
                results.push(check(
                    "AudioDeviceDestroyIOProcID",
                    AudioDeviceDestroyIOProcID(self.device, self.proc_id),
                ));
            }
            if self.device != 0 {
                results.push(check(
                    "AudioHardwareDestroyAggregateDevice",
                    AudioHardwareDestroyAggregateDevice(self.device),
                ));
            }
            // A tap exists only if `tap_fns` found the functions.
            if let (true, Some(fns)) = (self.tap != 0, tap_fns()) {
                results.push(check(
                    "AudioHardwareDestroyProcessTap",
                    (fns.destroy)(self.tap),
                ));
            }
            if !self.state.is_null() {
                drop(Box::from_raw(self.state));
            }
        }
        for e in results.into_iter().filter_map(Result::err) {
            eprintln!("capture: releasing the tap of {}: {e}", self.app);
        }
    }
}

/// The IOProc. The tap's input is float32, as every Core Audio IOProc buffer is; the
/// channels are in one interleaved buffer or one buffer each. Both shapes are summed per
/// frame here, then halved (or divided by the channel count) to a mono average.
unsafe extern "C-unwind" fn io_proc(
    _device: AudioObjectID,
    _now: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    _input_time: NonNull<AudioTimeStamp>,
    _output: NonNull<AudioBufferList>,
    _output_time: NonNull<AudioTimeStamp>,
    client: *mut c_void,
) -> i32 {
    // SAFETY: `client` is the `State` that `Tap::start` registered, alive until `drop`
    // has stopped this IOProc. Core Audio calls it from one thread at a time.
    let state = unsafe { &mut *client.cast::<State>() };
    // SAFETY: Core Audio passes a valid buffer list for this cycle with `mNumberBuffers`
    // buffers; the struct declares one, the rest follow it in memory.
    let buffers: &[AudioBuffer] = unsafe {
        let list = input.as_ptr();
        std::slice::from_raw_parts(
            (&raw const (*list).mBuffers).cast::<AudioBuffer>(),
            (*list).mNumberBuffers as usize,
        )
    };
    state.health.cycles.fetch_add(1, Ordering::Relaxed);

    let mut channels = 0usize;
    let mut frames = usize::MAX;
    for b in buffers {
        let ch = b.mNumberChannels as usize;
        if ch == 0 || b.mData.is_null() {
            continue;
        }
        channels += ch;
        frames = frames.min(b.mDataByteSize as usize / (4 * ch));
    }
    if channels == 0 || frames == usize::MAX {
        return 0;
    }
    let scale = 1.0 / channels as f32;
    let mut heard = false;
    let mono = (0..frames).map(|f| {
        let mut sum = 0.0f32;
        for b in buffers {
            let ch = b.mNumberChannels as usize;
            if ch == 0 || b.mData.is_null() {
                continue;
            }
            let data = b.mData.cast::<f32>();
            for c in 0..ch {
                // SAFETY: `f < frames`, so `f * ch + c` is inside this buffer's
                // `mDataByteSize` (checked above).
                sum += unsafe { *data.add(f * ch + c) };
            }
        }
        heard |= sum != 0.0;
        sum * scale
    });
    let prod = &mut state.prod;
    // If the mixer ever falls 2 s behind, the newest samples are dropped.
    state.resampler.process(mono, |y| {
        let _ = prod.try_push(y);
    });
    if heard {
        state.health.heard.store(true, Ordering::Relaxed);
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::macos::processes::audio_procs;
    use objc2_core_audio::kAudioHardwarePropertyTapList;

    /// Hardware test: taps an audio process, then checks that dropping the tap releases
    /// the tap and its aggregate device. Run with `cargo test releases -- --ignored`.
    #[test]
    #[ignore]
    fn dropping_a_tap_releases_the_tap_and_its_device() {
        let procs = audio_procs().unwrap();
        let tap = Tap::start("test", vec![procs[0].object]).unwrap();
        let (device, id) = (tap.device, tap.tap);
        let taps: Vec<AudioObjectID> =
            ca::get_list(ca::SYSTEM, kAudioHardwarePropertyTapList).unwrap();
        assert!(taps.contains(&id));
        assert!(ca::get::<f64>(device, kAudioDevicePropertyNominalSampleRate).is_ok());
        drop(tap);
        // Core Audio releases them a moment later.
        let gone = || {
            let taps: Vec<AudioObjectID> =
                ca::get_list(ca::SYSTEM, kAudioHardwarePropertyTapList).unwrap();
            !taps.contains(&id)
                && ca::get::<f64>(device, kAudioDevicePropertyNominalSampleRate).is_err()
        };
        let start = Instant::now();
        while !gone() && start.elapsed().as_secs() < 2 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        eprintln!("released after {:?}", start.elapsed());
        assert!(gone(), "the tap or its device outlived the drop");
    }
}
