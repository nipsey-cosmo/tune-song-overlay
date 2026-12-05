//! Lists apps that have audio sessions, for the app picker (DESIGN.md §3.5).

use windows::core::{Interface, Result};
use windows::Win32::Media::Audio::{
    eRender, AudioSessionStateActive, IAudioSessionControl2, IAudioSessionManager2,
    IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
};

use super::watcher::{processes, within};
use crate::audio::AppInfo;

pub fn list_apps() -> Result<Vec<AppInfo>> {
    let procs = processes()?;
    let own = std::process::id();
    let mut apps: Vec<AppInfo> = Vec::new();
    for (pid, playing) in pids()? {
        // Tune's own WebView2 plays the song clips (M5.5). It is not an app to pick.
        let Some(p) = procs
            .iter()
            .find(|p| p.pid == pid && !within(&procs, p, own))
        else {
            continue;
        };
        match apps.iter_mut().find(|a| a.exe == p.exe) {
            Some(app) => app.playing |= playing,
            None => apps.push(AppInfo {
                exe: p.exe.clone(),
                name: None,
                playing,
            }),
        }
    }
    apps.sort_by(|a, b| a.exe.cmp(&b.exe));
    Ok(apps)
}

/// Each process that has an audio session, and whether the session plays now. A process
/// with two sessions is in the list twice.
pub fn pids() -> Result<Vec<(u32, bool)>> {
    let mut pids = Vec::new();
    // SAFETY: COM calls with objects created here.
    unsafe {
        // Fails harmlessly if this thread is already in another apartment (e.g. the UI thread).
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        // Output (render) endpoints only. Tune never touches an input device (hard constraint 1).
        let devices = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for i in 0..devices.GetCount()? {
            let manager: IAudioSessionManager2 = devices.Item(i)?.Activate(CLSCTX_ALL, None)?;
            let sessions = manager.GetSessionEnumerator()?;
            for j in 0..sessions.GetCount()? {
                let session = sessions.GetSession(j)?;
                let Ok(pid) = session.cast::<IAudioSessionControl2>()?.GetProcessId() else {
                    continue;
                };
                // pid 0 is the system sounds session.
                if pid != 0 {
                    pids.push((pid, session.GetState()? == AudioSessionStateActive));
                }
            }
        }
    }
    Ok(pids)
}
