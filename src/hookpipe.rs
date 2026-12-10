//! The channel between Claude Code's PermissionRequest hook (`lista-hook.exe`) and Lišta: a named pipe
//! that only the signed-in user can open (its name carries the user's SID, its ACL lets in only that SID,
//! remote clients are refused). One request per connection: the hook writes the hook's JSON and a newline,
//! Lišta answers one line: `allow`, `deny` or `none`.

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// The signed-in user's SID as text ("S-1-5-21-…").
pub fn user_sid() -> Option<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        let mut buf = vec![0u8; len as usize];
        let ok = GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr() as *mut _), len, &mut len).is_ok();
        let _ = CloseHandle(token);
        if !ok {
            return None;
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut s = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut s).ok()?;
        let out = s.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(s.0 as *mut _)));
        out.filter(|v| v.starts_with("S-1-") && v.chars().all(|c| c.is_ascii_digit() || c == '-' || c == 'S'))
    }
}

pub fn pipe_name() -> Option<String> {
    user_sid().map(|sid| format!("\\\\.\\pipe\\lista-approvals-{sid}"))
}

/// Security attributes letting only this user in: the user owns the pipe (the hook checks that), the DACL
/// lets in only the user (protected, no inheritance), and the medium label keeps lower-integrity processes
/// of the same user from reading or writing it. Keep it alive while used.
pub struct OwnerOnly {
    sd: PSECURITY_DESCRIPTOR,
    pub attrs: SECURITY_ATTRIBUTES,
}

impl OwnerOnly {
    pub fn new() -> Option<Self> {
        let sid = user_sid()?;
        let sddl: Vec<u16> = format!("O:{sid}D:P(A;;GA;;;{sid})S:(ML;;NWNRNX;;;ME)").encode_utf16().chain(Some(0)).collect();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()), SDDL_REVISION_1, &mut sd, None).ok()? };
        let attrs = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: false.into() };
        Some(OwnerOnly { sd, attrs })
    }
}

impl Drop for OwnerOnly {
    fn drop(&mut self) {
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.sd.0)));
        }
    }
}

/// Requests longer than this are refused (a hook input is a few kilobytes).
pub const MAX_REQUEST: usize = 1 << 20;

fn token_user_sid(token: HANDLE) -> Option<Vec<u8>> {
    unsafe {
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        let mut buf = vec![0u8; len as usize];
        GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr() as *mut _), len, &mut len).ok()?;
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let n = windows::Win32::Security::GetLengthSid(user.User.Sid) as usize;
        Some(std::slice::from_raw_parts(user.User.Sid.0 as *const u8, n).to_vec())
    }
}

fn token_integrity(token: HANDLE) -> Option<u32> {
    use windows::Win32::Security::{GetSidSubAuthority, GetSidSubAuthorityCount, TokenIntegrityLevel, TOKEN_MANDATORY_LABEL};
    unsafe {
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut len);
        let mut buf = vec![0u8; len as usize];
        GetTokenInformation(token, TokenIntegrityLevel, Some(buf.as_mut_ptr() as *mut _), len, &mut len).ok()?;
        let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        let count = *GetSidSubAuthorityCount(label.Label.Sid) as u32;
        (count > 0).then(|| *GetSidSubAuthority(label.Label.Sid, count - 1))
    }
}

fn process_identity(process: HANDLE) -> Option<(Vec<u8>, u32)> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        let out = token_user_sid(token).zip(token_integrity(token));
        let _ = CloseHandle(token);
        out
    }
}

/// The pipe object itself is owned by this user. Another account cannot make our SID the owner of its pipe,
/// so this holds even when the server's process id has been reused.
fn pipe_owned_by_us(pipe: HANDLE) -> bool {
    use windows::Win32::Security::Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT};
    use windows::Win32::Security::{EqualSid, OWNER_SECURITY_INFORMATION, PSID};
    unsafe {
        let mut owner = PSID::default();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        if GetSecurityInfo(pipe, SE_KERNEL_OBJECT, OWNER_SECURITY_INFORMATION, Some(&mut owner), None, None, None, Some(&mut sd)).is_err() {
            return false;
        }
        let mut token = HANDLE::default();
        let ours = if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_ok() {
            let sid = token_user_sid(token);
            let _ = CloseHandle(token);
            sid
        } else {
            None
        };
        let ok = match ours {
            Some(mut buf) if !owner.0.is_null() => EqualSid(owner, PSID(buf.as_mut_ptr() as *mut _)).is_ok(),
            _ => false,
        };
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        ok
    }
}

/// The pipe is owned by this user and the process serving it runs as this same user, at this process's
/// integrity level or higher. Without this, another account could take the pipe's name first and answer for Lišta.
pub fn server_is_trusted(pipe: HANDLE) -> bool {
    if !pipe_owned_by_us(pipe) {
        return false;
    }
    use windows::Win32::System::Pipes::GetNamedPipeServerProcessId;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let mut pid = 0u32;
        if GetNamedPipeServerProcessId(pipe, &mut pid).is_err() || pid == 0 {
            return false;
        }
        let Ok(server) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let theirs = process_identity(server);
        let _ = CloseHandle(server);
        let Some((their_sid, their_il)) = theirs else { return false };
        let Some((our_sid, our_il)) = process_identity(GetCurrentProcess()) else { return false };
        their_sid == our_sid && their_il >= our_il.max(0x2000)
    }
}
