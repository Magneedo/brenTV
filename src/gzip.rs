//! Unpacks gzip with the system's zlib.

use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void};

use anyhow::{Result, anyhow, bail};

#[repr(C)]
struct Stream {
    next_in: *const u8,
    avail_in: c_uint,
    total_in: c_ulong,
    next_out: *mut u8,
    avail_out: c_uint,
    total_out: c_ulong,
    msg: *const c_char,
    state: *mut c_void,
    alloc: *const c_void,
    free: *const c_void,
    opaque: *mut c_void,
    data_type: c_int,
    adler: c_ulong,
    reserved: c_ulong,
}

struct Zlib {
    init: unsafe extern "C" fn(*mut Stream, c_int, *const c_char, c_int) -> c_int,
    inflate: unsafe extern "C" fn(*mut Stream, c_int) -> c_int,
    reset: unsafe extern "C" fn(*mut Stream) -> c_int,
    end: unsafe extern "C" fn(*mut Stream) -> c_int,
}

#[cfg(target_os = "ios")]
fn zlib() -> Option<Zlib> {
    #[link(name = "z")]
    unsafe extern "C" {
        fn inflateInit2_(s: *mut Stream, bits: c_int, version: *const c_char, size: c_int)
        -> c_int;
        fn inflate(s: *mut Stream, flush: c_int) -> c_int;
        fn inflateReset(s: *mut Stream) -> c_int;
        fn inflateEnd(s: *mut Stream) -> c_int;
    }
    Some(Zlib {
        init: inflateInit2_,
        inflate,
        reset: inflateReset,
        end: inflateEnd,
    })
}

#[cfg(not(target_os = "ios"))]
fn zlib() -> Option<Zlib> {
    use crate::net::{library, symbol};
    let z = library(&[c"libz.so.1", c"libz-ng.so.2"])?;
    unsafe {
        Some(Zlib {
            init: symbol(z, c"inflateInit2_")?,
            inflate: symbol(z, c"inflate")?,
            reset: symbol(z, c"inflateReset")?,
            end: symbol(z, c"inflateEnd")?,
        })
    }
}

pub fn unpack(packed: &[u8], limit: usize) -> Result<Vec<u8>> {
    const DONE: c_int = 1;
    /// A window of 32 KiB, and the headers of gzip.
    const GZIP: c_int = 15 + 16;
    let z = zlib().ok_or_else(|| anyhow!("There is no zlib to unpack it"))?;
    let mut s: Stream = unsafe { std::mem::zeroed() };
    let size = size_of::<Stream>() as c_int;
    if unsafe { (z.init)(&mut s, GZIP, c"1.2.0".as_ptr(), size) } != 0 {
        bail!("There is no zlib to unpack it");
    }
    let mut out = Vec::with_capacity((packed.len() * 8).min(limit));
    let mut block = vec![0u8; 256 << 10];
    (s.next_in, s.avail_in) = (packed.as_ptr(), packed.len() as c_uint);
    let result = loop {
        (s.next_out, s.avail_out) = (block.as_mut_ptr(), block.len() as c_uint);
        let code = unsafe { (z.inflate)(&mut s, 0) };
        let new = block.len() - s.avail_out as usize;
        if out.len() + new > limit {
            break Err(anyhow!("It is too large"));
        }
        out.extend_from_slice(&block[..new]);
        match code {
            DONE if s.avail_in == 0 => break Ok(()),
            // Several files can follow each other.
            DONE => {
                unsafe { (z.reset)(&mut s) };
            }
            0 if new > 0 || s.avail_in > 0 => {}
            _ => break Err(anyhow!("The packed file is damaged")),
        }
    };
    unsafe { (z.end)(&mut s) };
    result.map(|()| out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn files_are_unpacked() {
        // "hello\n", twice.
        let one = b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x00\x03\xcbH\xcd\xc9\xc9\xe7\x02\x00 0:6\x06\x00\x00\x00";
        let two = [&one[..], one].concat();
        assert_eq!(super::unpack(&two, 100).unwrap(), b"hello\nhello\n");
        assert!(super::unpack(&two, 11).is_err());
        assert!(super::unpack(&one[..20], 100).is_err());
        assert!(super::unpack(b"\x1f\x8b", 100).is_err());
    }
}
