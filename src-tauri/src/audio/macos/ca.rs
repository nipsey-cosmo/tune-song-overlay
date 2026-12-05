//! Small typed wrappers over Core Audio's property calls.

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2_core_audio::{
    kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeGlobal, kAudioObjectSystemObject,
    AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize, AudioObjectID,
    AudioObjectPropertyAddress, AudioObjectPropertySelector,
};

/// The system object, which holds the process and device lists.
pub const SYSTEM: AudioObjectID = kAudioObjectSystemObject as AudioObjectID;

/// A Core Audio call failed with this status (often four characters, such as `!obj`).
#[derive(Debug, thiserror::Error)]
#[error("{what} failed: {}", fourcc(*.status))]
pub struct Error {
    pub what: &'static str,
    pub status: i32,
}

pub type Result<T> = std::result::Result<T, Error>;

/// Turns a status into `Ok` if it is 0.
pub fn check(what: &'static str, status: i32) -> Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(Error { what, status })
    }
}

/// `'!obj'` for a status made of four printable characters, else the number.
fn fourcc(status: i32) -> String {
    let b = status.to_be_bytes();
    if b.iter().all(|c| c.is_ascii_graphic() || *c == b' ') {
        format!("'{}'", String::from_utf8_lossy(&b))
    } else {
        status.to_string()
    }
}

fn address(selector: AudioObjectPropertySelector) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    }
}

/// A fixed-size property, such as a number or a struct.
/// `T` must be the plain C type that Core Audio writes for this selector.
pub fn get<T: Copy + Default>(object: AudioObjectID, selector: u32) -> Result<T> {
    let addr = address(selector);
    let mut value = T::default();
    let mut size = size_of::<T>() as u32;
    // SAFETY: `value` has room for `size` bytes, and `T` is the type of this property.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&addr),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast::<c_void>(),
        )
    };
    check("AudioObjectGetPropertyData", status)?;
    Ok(value)
}

/// A property that is an array of `T`, such as a list of object IDs.
pub fn get_list<T: Copy + Default>(object: AudioObjectID, selector: u32) -> Result<Vec<T>> {
    let addr = address(selector);
    let mut size = 0u32;
    // SAFETY: plain size query on a valid address.
    let status = unsafe {
        AudioObjectGetPropertyDataSize(
            object,
            NonNull::from(&addr),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
        )
    };
    check("AudioObjectGetPropertyDataSize", status)?;
    let mut list = vec![T::default(); size as usize / size_of::<T>()];
    if list.is_empty() {
        return Ok(list);
    }
    let mut size = (list.len() * size_of::<T>()) as u32;
    // SAFETY: `list` has room for `size` bytes of `T`. The list may have shrunk since the
    // size query; Core Audio then writes less and says so in `size`.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&addr),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::new_unchecked(list.as_mut_ptr()).cast::<c_void>(),
        )
    };
    check("AudioObjectGetPropertyData", status)?;
    list.truncate(size as usize / size_of::<T>());
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_read_as_four_characters_when_they_can() {
        assert_eq!(fourcc(0x216f626a), "'!obj'");
        assert_eq!(fourcc(-50), "-50");
    }
}
