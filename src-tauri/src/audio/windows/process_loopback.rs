//! One WASAPI process-loopback stream: an app and its child processes (DESIGN.md §5.1).
//!
//! A process-loopback client has no mix format (`GetMixFormat` returns E_NOTIMPL), so the
//! audio engine always converts to whatever format we ask for. We ask for 16 kHz mono f32
//! directly (AUTOCONVERTPCM + SRC_DEFAULT_QUALITY): one resample by Windows, none in Tune.

use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use ringbuf::traits::{Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};
use windows::core::{implement, Error, Interface, Owned, Ref, Result, HRESULT};
use windows::Win32::Foundation::{E_FAIL, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioCaptureClient, IAudioClient, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX,
};
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoInitializeEx, BLOB, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;

use crate::audio::SAMPLE_RATE;

/// Queue between this capture thread and the mixer: 2 s, drained every 50 ms.
const QUEUE: usize = SAMPLE_RATE as usize * 2;
/// WASAPI buffer, in 100 ns units (100 ms).
const BUFFER_HNS: i64 = 1_000_000;
/// How often an idle capture thread checks its stop flag.
const WAIT_MS: u32 = 200;

pub struct Stream {
    pub pid: u32,
    pub exe: String,
    pub cons: HeapCons<f32>,
    stop: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Stream {
    pub fn start(pid: u32, exe: String) -> std::io::Result<Self> {
        let (prod, cons) = HeapRb::<f32>::new(QUEUE).split();
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let thread = {
            let (stop, done) = (stop.clone(), done.clone());
            thread::Builder::new()
                .name(format!("capture-{pid}"))
                .spawn(move || run(pid, prod, &stop, &done))?
        };
        Ok(Self {
            pid,
            exe,
            cons,
            stop,
            done,
            thread: Some(thread),
        })
    }

    /// The capture thread has exited (the app closed, or capture failed).
    pub fn finished(&self) -> bool {
        self.done.load(Ordering::Relaxed)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join(); // at most WAIT_MS
        }
    }
}

fn run(pid: u32, mut prod: HeapProd<f32>, stop: &AtomicBool, done: &AtomicBool) {
    // SAFETY: COM calls on this thread only, with objects this thread creates.
    if let Err(e) = unsafe { capture(pid, &mut prod, stop) } {
        eprintln!("capture: pid {pid} ended: {e}");
    }
    done.store(true, Ordering::Relaxed);
}

/// Setup may allocate; the loop after `Start` does not (no locks, allocation or I/O).
unsafe fn capture(pid: u32, prod: &mut HeapProd<f32>, stop: &AtomicBool) -> Result<()> {
    // ponytail: no CoUninitialize; the thread ends right after this returns.
    CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
    // Declared before the client, so it's closed after the client releases it.
    let event = Owned::new(CreateEventW(None, false, false, None)?);
    let client = activate(pid)?;

    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
        nChannels: 1,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * 4,
        nBlockAlign: 4,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_LOOPBACK
            | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
        BUFFER_HNS,
        0,
        &format,
        None,
    )?;
    client.SetEventHandle(*event)?;
    let capture: IAudioCaptureClient = client.GetService()?;
    client.Start()?;

    while !stop.load(Ordering::Relaxed) {
        if WaitForSingleObject(*event, WAIT_MS) != WAIT_OBJECT_0 {
            continue;
        }
        while capture.GetNextPacketSize()? > 0 {
            let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
            capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
            // If the mixer ever falls 2 s behind, the newest samples are dropped.
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                prod.push_iter(std::iter::repeat_n(0.0, frames as usize));
            } else {
                // SAFETY: WASAPI hands us `frames` mono f32 frames in the format we asked for.
                prod.push_slice(std::slice::from_raw_parts(
                    data as *const f32,
                    frames as usize,
                ));
            }
            capture.ReleaseBuffer(frames)?;
        }
    }
    let _ = client.Stop();
    Ok(())
}

/// Activates a loopback IAudioClient on `pid` and its child processes.
unsafe fn activate(pid: u32) -> Result<IAudioClient> {
    let params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    // A VT_BLOB pointing at `params` on the stack. ManuallyDrop is essential: the windows
    // crate's PROPVARIANT Drop calls PropVariantClear, which would CoTaskMemFree that
    // stack pointer and corrupt the heap.
    let mut prop = ManuallyDrop::new(PROPVARIANT::default());
    let inner = &mut *prop.Anonymous.Anonymous;
    inner.vt = VT_BLOB;
    inner.Anonymous.blob = BLOB {
        cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
        pBlobData: &params as *const _ as *mut u8,
    };

    let done = Owned::new(CreateEventW(None, false, false, None)?);
    let handler: IActivateAudioInterfaceCompletionHandler = Completion(*done).into();
    let op = ActivateAudioInterfaceAsync(
        VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
        &IAudioClient::IID,
        Some(&*prop),
        &handler,
    )?;
    if WaitForSingleObject(*done, 5_000) != WAIT_OBJECT_0 {
        // The handler may still fire later and signal the event, so never close it.
        std::mem::forget(done);
        return Err(E_FAIL.into());
    }
    let mut hr = HRESULT(0);
    let mut client = None;
    op.GetActivateResult(&mut hr, &mut client)?;
    hr.ok()?;
    client.ok_or_else(|| Error::from(E_FAIL))?.cast()
}

/// Signals an event when activation finishes. `#[implement]` objects are agile, which
/// ActivateAudioInterfaceAsync requires.
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Completion(HANDLE);

impl IActivateAudioInterfaceCompletionHandler_Impl for Completion_Impl {
    fn ActivateCompleted(&self, _op: Ref<'_, IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
        // SAFETY: the event outlives this handler (see `activate`).
        unsafe { SetEvent(self.0) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression test for the PROPVARIANT double free (STATUS_HEAP_CORRUPTION).
    /// Needs the Windows audio service, so it's ignored by default: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn activating_twice_does_not_corrupt_the_heap() {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            for _ in 0..2 {
                activate(std::process::id()).unwrap();
            }
        }
    }
}
