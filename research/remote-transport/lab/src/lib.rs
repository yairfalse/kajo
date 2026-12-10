//! Research only. One application protocol (the native execution lab's KNP1) carried
//! unchanged over four transports. The default build is std only: no async runtime and
//! no network stack. Everything that needs one sits behind `net`, `quic` or `iroh`.
pub mod client;
pub mod knp;
pub mod link;
pub mod mux;
pub mod ssh;

#[cfg(feature = "iroh")]
pub mod iroh_link;
#[cfg(feature = "net")]
pub mod net;
#[cfg(feature = "quic")]
pub mod quic;

use std::io;

pub fn bad(s: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s.into())
}
pub fn hex(b: &[u8]) -> String {
    b.iter().map(|a| format!("{a:02x}")).collect()
}
pub fn unhex<const N: usize>(s: &str) -> io::Result<[u8; N]> {
    if s.len() != 2 * N || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad("bad hexadecimal value"));
    }
    let mut a = [0; N];
    for (i, o) in a.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).map_err(|_| bad("hex"))?
    }
    Ok(a)
}
