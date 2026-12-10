//! Which build of Runwick this process runs: the UUID the linker stores in the executable
//! (`LC_UUID` on macOS). The version number stays the same across builds of one release, so a
//! window and its host compare this to notice that the app was replaced while the host kept
//! running.

use std::sync::OnceLock;

/// The running program's build id (32 hex digits), or `None` where it cannot be read.
pub fn get() -> Option<&'static str> {
    static ID: OnceLock<Option<String>> = OnceLock::new();
    ID.get_or_init(read).as_deref()
}

/// First 8 digits, for display.
pub fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

#[cfg(target_os = "macos")]
fn read() -> Option<String> {
    unsafe extern "C" {
        // <crt_externs.h>: the Mach-O header of the main executable.
        fn _NSGetMachExecuteHeader() -> *const u8;
    }
    // SAFETY: the header and its load commands stay mapped for the life of the process; this
    // reads them in memory, so it describes the code actually running, not the file on disk that
    // may have been replaced since.
    let header = unsafe { _NSGetMachExecuteHeader() };
    if header.is_null() {
        return None;
    }
    let word = |offset: usize| unsafe { std::ptr::read_unaligned(header.add(offset) as *const u32) };
    const MH_MAGIC_64: u32 = 0xfeed_facf;
    const MH_EXECUTE: u32 = 2;
    const HEADER_64: usize = 32;
    if word(0) != MH_MAGIC_64 || word(12) != MH_EXECUTE {
        return None;
    }
    let (count, size) = (word(16), word(20) as usize);
    let commands = unsafe { std::slice::from_raw_parts(header.add(HEADER_64), size) };
    uuid_in(commands, count).map(|bytes| bytes.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(not(target_os = "macos"))]
fn read() -> Option<String> {
    None
}

/// The `LC_UUID` payload among `count` Mach-O load commands.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn uuid_in(commands: &[u8], count: u32) -> Option<[u8; 16]> {
    const LC_UUID: u32 = 0x1b;
    let u32_at = |at: usize| commands.get(at..at + 4).map(|b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]]));
    let mut at = 0usize;
    for _ in 0..count {
        let (cmd, len) = (u32_at(at)?, u32_at(at + 4)? as usize);
        if len < 8 {
            return None;
        }
        if cmd == LC_UUID {
            return commands.get(at + 8..at + 24)?.try_into().ok();
        }
        at = at.checked_add(len)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(cmd: u32, payload: &[u8]) -> Vec<u8> {
        let mut v = cmd.to_ne_bytes().to_vec();
        v.extend(((8 + payload.len()) as u32).to_ne_bytes());
        v.extend(payload);
        v
    }

    #[test]
    fn finds_the_uuid_command_after_others_and_rejects_broken_lists() {
        let id: Vec<u8> = (1..=16).collect();
        let mut list = command(0x19, &[0; 64]);
        list.extend(command(0x1b, &id));
        assert_eq!(uuid_in(&list, 2).map(|u| u.to_vec()), Some(id.clone()));
        // Counted past the end, a zero-length command, a truncated payload.
        assert_eq!(uuid_in(&command(0x19, &[0; 8]), 3), None);
        assert_eq!(uuid_in(&[0x1b, 0, 0, 0, 0, 0, 0, 0], 1), None);
        assert_eq!(uuid_in(&command(0x1b, &id[..10]), 1), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn this_program_has_a_stable_build_id() {
        let id = get().expect("the linker writes LC_UUID");
        assert_eq!(id.len(), 32);
        assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(get(), Some(id));
        assert_eq!(short(id).len(), 8);
    }
}
