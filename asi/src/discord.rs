//! Discord's local RPC pipe (\\.\pipe\discord-ipc-0 to -9), spoken by hand so that every read and write has a timeout:
//! a Discord that hangs, or a pipe nobody answers, costs the presence thread a few seconds and never touches the game.
//! A frame is a u32 opcode and a u32 length (both little-endian), then that many bytes of JSON. Opcodes: 0 handshake,
//! 1 frame, 2 close, 3 ping, 4 pong.
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_IO_PENDING, ERROR_MORE_DATA, GENERIC_READ, GENERIC_WRITE,
                                     HANDLE, INVALID_HANDLE_VALUE, TRUE, FALSE, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
                                              SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

/// Longest time for one whole frame, read or written (a peer that trickles bytes does not get more).
const TIMEOUT_MS: u32 = 3000;
/// Largest frame we accept from Discord (its answers are a few KB).
const MAX_FRAME: usize = 1 << 20;
/// Discord's messages go into the log cut to this many characters.
const MAX_MESSAGE: usize = 200;

fn message(v: &Value) -> String { v.as_str().unwrap_or("?").chars().take(MAX_MESSAGE).collect() }
fn json(b: &[u8]) -> Value { serde_json::from_slice(b).unwrap_or(Value::Null) }

pub enum Error {
    /// The pipe broke, timed out or was closed: connect again later.
    Io(String),
    /// Discord answered with an error (the connection itself is fine).
    Rejected(String),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self { Error::Io(s) => write!(f, "{s}"), Error::Rejected(s) => write!(f, "Discord rejected the presence: {s}") }
    }
}

pub struct Client { pipe: HANDLE, event: HANDLE, nonce: u64 }

impl Drop for Client {
    fn drop(&mut self) { unsafe { CloseHandle(self.pipe); CloseHandle(self.event); } }
}

/// One frame: opcode, length, payload.
pub fn frame(op: u32, payload: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(8 + payload.len());
    b.extend_from_slice(&op.to_le_bytes());
    b.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    b.extend_from_slice(payload);
    b
}
/// (opcode, length) from a frame header.
pub fn header(h: &[u8; 8]) -> (u32, usize) {
    (u32::from_le_bytes([h[0], h[1], h[2], h[3]]), u32::from_le_bytes([h[4], h[5], h[6], h[7]]) as usize)
}

impl Client {
    /// Open the first Discord pipe that completes the handshake for `app_id`.
    pub fn connect(app_id: &str) -> Result<Client, String> {
        let mut last = "Discord is not running (no discord-ipc pipe)".to_string();
        for i in 0..10 {
            let name: Vec<u16> = format!(r"\\?\pipe\discord-ipc-{i}").encode_utf16().chain(Some(0)).collect();
            // identification only: whoever owns the pipe may learn who we are, but cannot act as the game's user
            let pipe = unsafe { CreateFileW(name.as_ptr(), GENERIC_READ | GENERIC_WRITE, 0, std::ptr::null(), OPEN_EXISTING,
                                            FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION, std::ptr::null_mut()) };
            if pipe == INVALID_HANDLE_VALUE || pipe.is_null() { continue; }
            let event = unsafe { CreateEventW(std::ptr::null(), TRUE, FALSE, std::ptr::null()) };
            if event.is_null() { unsafe { CloseHandle(pipe); } return Err("CreateEventW failed".into()); }
            let mut c = Client { pipe, event, nonce: 0 };
            match c.handshake(app_id) {
                Ok(()) => return Ok(c),
                Err(e) => last = format!("discord-ipc-{i}: {e}"), // dropped: closed
            }
        }
        Err(last)
    }

    fn handshake(&mut self, app_id: &str) -> Result<(), String> {
        self.send(0, &json!({ "v": 1, "client_id": app_id })).map_err(|e| e.to_string())?;
        for _ in 0..8 {
            let (op, raw) = self.recv().map_err(|e| e.to_string())?;
            match op {
                3 => self.send_raw(4, &raw).map_err(|e| e.to_string())?, // ping: pong with the same bytes
                1 if json(&raw)["evt"].as_str() == Some("READY") => return Ok(()),
                2 => return Err(format!("Discord closed the connection: {}", message(&json(&raw)["message"]))),
                _ => return Err(format!("unexpected handshake answer (opcode {op})")),
            }
        }
        Err("no READY from Discord".into())
    }

    /// Show `activity` (None: clear it) for the process `pid`, and read Discord's answer to it.
    pub fn set_activity(&mut self, pid: u32, activity: Option<Value>) -> Result<(), Error> {
        self.nonce += 1;
        let nonce = self.nonce.to_string();
        let mut args = json!({ "pid": pid });
        if let Some(a) = activity { args["activity"] = a; }
        self.send(1, &json!({ "cmd": "SET_ACTIVITY", "args": args, "nonce": nonce }))?;
        // Discord answers every command; read until our answer, so the pipe never fills with unread replies
        for _ in 0..8 {
            let (op, raw) = self.recv()?;
            match op {
                3 => self.send_raw(4, &raw)?, // ping: pong with the same bytes
                2 => return Err(Error::Io(format!("Discord closed the connection: {}", message(&json(&raw)["message"])))),
                1 => {
                    let v = json(&raw);
                    if v["nonce"].as_str() != Some(nonce.as_str()) { continue; }
                    return if v["evt"].as_str() == Some("ERROR") { Err(Error::Rejected(message(&v["data"]["message"]))) } else { Ok(()) };
                }
                _ => {}
            }
        }
        Err(Error::Io("no answer to SET_ACTIVITY".into()))
    }

    fn send(&mut self, op: u32, v: &Value) -> Result<(), Error> {
        let payload = serde_json::to_vec(v).map_err(|e| Error::Io(e.to_string()))?;
        self.send_raw(op, &payload)
    }

    fn send_raw(&mut self, op: u32, payload: &[u8]) -> Result<(), Error> {
        let b = frame(op, payload);
        let deadline = Instant::now() + Duration::from_millis(TIMEOUT_MS as u64);
        let mut done = 0;
        while done < b.len() {
            let n = unsafe { self.io(true, b.as_ptr().add(done) as *mut u8, (b.len() - done) as u32, deadline)? };
            if n == 0 { return Err(Error::Io("the pipe took nothing".into())); }
            done += n as usize;
        }
        Ok(())
    }

    /// One frame: (opcode, payload bytes).
    fn recv(&mut self) -> Result<(u32, Vec<u8>), Error> {
        let deadline = Instant::now() + Duration::from_millis(TIMEOUT_MS as u64);
        let mut h = [0u8; 8];
        self.read_exact(&mut h, deadline)?;
        let (op, len) = header(&h);
        if len > MAX_FRAME { return Err(Error::Io(format!("frame of {len} bytes"))); }
        let mut payload = vec![0u8; len];
        self.read_exact(&mut payload, deadline)?;
        Ok((op, payload))
    }

    fn read_exact(&mut self, buf: &mut [u8], deadline: Instant) -> Result<(), Error> {
        let mut done = 0;
        while done < buf.len() {
            let n = unsafe { self.io(false, buf.as_mut_ptr().add(done), (buf.len() - done) as u32, deadline)? };
            if n == 0 { return Err(Error::Io("Discord closed the pipe".into())); }
            done += n as usize;
        }
        Ok(())
    }

    /// One overlapped read or write of up to `len` bytes at `buf`, until `deadline` at most. On a timeout the I/O is
    /// cancelled and waited for before returning: the OVERLAPPED and the buffer must outlive it.
    unsafe fn io(&mut self, write: bool, buf: *mut u8, len: u32, deadline: Instant) -> Result<u32, Error> {
        let left = deadline.saturating_duration_since(Instant::now()).as_millis().min(TIMEOUT_MS as u128) as u32;
        if left == 0 { return Err(Error::Io(format!("Discord did not answer within {} s", TIMEOUT_MS / 1000))); }
        let mut ov: OVERLAPPED = std::mem::zeroed();
        ov.hEvent = self.event; // ReadFile/WriteFile reset it when they start
        let ok = if write { WriteFile(self.pipe, buf, len, std::ptr::null_mut(), &mut ov) }
                 else { ReadFile(self.pipe, buf, len, std::ptr::null_mut(), &mut ov) };
        if ok == 0 {
            let e = GetLastError();
            if e == ERROR_MORE_DATA { return Ok(len); } // a message-mode pipe with more to come: the buffer is full
            if e != ERROR_IO_PENDING { return Err(Error::Io(format!("pipe {} failed (error {e})", if write { "write" } else { "read" }))); }
            if WaitForSingleObject(self.event, left) != WAIT_OBJECT_0 {
                CancelIoEx(self.pipe, &ov);
                let mut n = 0u32;
                GetOverlappedResult(self.pipe, &ov, &mut n, TRUE); // waits until the cancelled I/O has let go of ov and buf
                return Err(Error::Io(format!("Discord did not answer within {} s", TIMEOUT_MS / 1000)));
            }
        }
        let mut n = 0u32;
        if GetOverlappedResult(self.pipe, &ov, &mut n, FALSE) == 0 {
            let e = GetLastError();
            if e == ERROR_MORE_DATA { return Ok(n); }
            return Err(Error::Io(format!("pipe {} failed (error {e})", if write { "write" } else { "read" })));
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frame_round_trip() {
        let f = frame(1, br#"{"cmd":"SET_ACTIVITY"}"#);
        let h: [u8; 8] = f[..8].try_into().unwrap();
        assert_eq!(header(&h), (1, 22));
        assert_eq!(&f[8..], br#"{"cmd":"SET_ACTIVITY"}"#);
    }
}
