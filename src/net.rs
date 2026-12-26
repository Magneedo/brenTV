//! HTTP for providers, guides, downloads and sync; the system's own library
//! does it.

use std::ffi::{CStr, c_void};

use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, anyhow, bail};

use crate::address;

#[cfg(not(target_os = "ios"))]
use crate::curl as system;
#[cfg(target_os = "ios")]
use crate::ios as system;

/// Opens the first of `names` that is installed.
pub fn library(names: &[&CStr]) -> Option<*mut c_void> {
    names
        .iter()
        .map(|n| unsafe { libc::dlopen(n.as_ptr(), libc::RTLD_NOW) })
        .find(|l| !l.is_null())
}

/// # Safety
/// `F` must be the function pointer type of the symbol called `name`.
pub unsafe fn symbol<F: Copy>(library: *mut c_void, name: &CStr) -> Option<F> {
    const { assert!(size_of::<F>() == size_of::<*mut c_void>()) };
    let p = unsafe { libc::dlsym(library, name.as_ptr()) };
    (!p.is_null()).then(|| unsafe { std::mem::transmute_copy(&p) })
}

pub const AGENT: &str = "brenTV";

/// What to ask for, and how patiently. Times are in seconds, 0 is no limit.
pub struct Request<'a> {
    pub url: &'a str,
    /// Empty: "brenTV".
    pub agent: &'a str,
    pub headers: Vec<(&'a str, &'a str)>,
    /// Sent with PUT when present; the request is a GET without it.
    pub put: Option<&'a [u8]>,
    /// More bytes than this are refused.
    pub limit: u64,
    pub redirects: usize,
    pub connect: u32,
    /// Without a single byte.
    pub idle: u32,
    pub total: u32,
    /// The bytes as they are stored, not packed for the way.
    pub exact: bool,
    /// Ends the request early when it becomes true.
    pub stop: Option<&'a AtomicBool>,
}

impl<'a> Request<'a> {
    pub fn new(url: &'a str) -> Request<'a> {
        Request {
            url,
            agent: "",
            headers: vec![],
            put: None,
            limit: 512 << 20,
            redirects: 10,
            connect: 10,
            idle: 30,
            total: 0,
            exact: false,
            stop: None,
        }
    }
}

#[derive(Clone, Default)]
pub struct Answer {
    pub status: u16,
    /// The address that answered, after redirects.
    pub url: String,
    pub headers: Vec<(String, String)>,
}

impl Answer {
    pub fn header(&self, name: &str) -> Option<&str> {
        let mut found = self.headers.iter().rev();
        found.find(|h| h.0 == name).map(|h| h.1.as_str())
    }

    pub fn length(&self) -> Option<i64> {
        self.header("content-length")?.parse().ok()
    }

    pub fn is_good(&self) -> bool {
        (200..300).contains(&self.status)
    }

    fn is_redirect(&self) -> bool {
        matches!(self.status, 301 | 302 | 303 | 307 | 308) && self.header("location").is_some()
    }
}

/// Takes the pieces of a body: first an empty one, once the headers are
/// known, then what arrives. False when no more is wanted.
pub type Sink<'a> = dyn FnMut(&Answer, &[u8]) -> Result<bool> + 'a;

/// A request on its way, for what sends it to fill in.
pub struct Transfer<'a, 'b> {
    pub answer: Answer,
    sink: &'a mut Sink<'b>,
    begun: bool,
    left: u64,
    done: Option<Result<()>>,
}

impl Transfer<'_, '_> {
    /// A line of the headers. A new status line starts them anew.
    pub fn header(&mut self, line: &str) {
        if line.starts_with("HTTP/") {
            let status = line.split(' ').nth(1).and_then(|s| s.trim().parse().ok());
            self.answer.status = status.unwrap_or(0);
            self.answer.headers.clear();
        } else if let Some((name, value)) = line.split_once(':') {
            let header = (name.trim().to_ascii_lowercase(), value.trim().to_string());
            self.answer.headers.push(header);
        }
    }

    /// Takes a piece of the body; false when no more is wanted.
    pub fn body(&mut self, part: &[u8]) -> bool {
        if self.answer.is_redirect() {
            return true;
        }
        if self.done.is_none() {
            self.done = self
                .take(part)
                .map_or_else(|e| Some(Err(e)), |more| (!more).then_some(Ok(())));
        }
        self.done.is_none()
    }

    fn take(&mut self, part: &[u8]) -> Result<bool> {
        if !std::mem::replace(&mut self.begun, true) && !(self.sink)(&self.answer, &[])? {
            return Ok(false);
        }
        self.left = self
            .left
            .checked_sub(part.len() as u64)
            .ok_or_else(|| anyhow!(TOO_MUCH))?;
        Ok(part.is_empty() || (self.sink)(&self.answer, part)?)
    }
}

/// Why nothing came back.
#[derive(Debug)]
pub enum Trouble {
    Late,
    NoConnection,
    NotSecure,
    Certificate,
    Other,
}

impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Trouble::Late => "The server took too long",
            Trouble::NoConnection => "Could not reach the server",
            Trouble::NotSecure => "The server offers no secure connection",
            Trouble::Certificate => "The server's certificate could not be verified",
            Trouble::Other => "The request failed",
        })
    }
}
impl std::error::Error for Trouble {}

const TOO_MUCH: &str = "The server sent too much";
pub const REDIRECT_BLOCKED: &str =
    "Provider redirect blocked. Check for a redirect loop or a switch from HTTPS to HTTP.";

/// Sends `request` and passes the answer to `sink`. Redirects are followed,
/// but never from an encrypted address to a plain one: addresses and headers
/// can carry credentials. Error texts never hold the address.
pub fn send(request: &Request, sink: &mut Sink) -> Result<Answer> {
    let mut url = address::join(request.url, "").ok_or_else(|| anyhow!("Invalid address"))?;
    if !url.starts_with("http") {
        bail!("Invalid address");
    }
    for _ in 0..=request.redirects {
        let mut t = Transfer {
            answer: Answer {
                url: url.clone(),
                ..Default::default()
            },
            sink: &mut *sink,
            begun: false,
            left: request.limit,
            done: None,
        };
        let sent = system::send(request, &url, &mut t)?;
        if let Some(done) = t.done.take() {
            return done.map(|()| t.answer);
        }
        if request.stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
            return Ok(t.answer);
        }
        sent?;
        if !t.answer.is_redirect() {
            // An empty body: the sink still wants to know of the headers.
            t.body(&[]);
            return t.done.take().unwrap_or(Ok(())).map(|()| t.answer);
        }
        let next = t
            .answer
            .header("location")
            .and_then(|to| address::join(&url, to));
        let next = next.filter(|n| {
            n.starts_with("https:") || (n.starts_with("http:") && url.starts_with("http:"))
        });
        url = next.ok_or_else(|| anyhow!(REDIRECT_BLOCKED))?;
    }
    bail!(REDIRECT_BLOCKED)
}

/// The body of a good answer.
pub fn fetch(request: &Request) -> Result<(Answer, Vec<u8>)> {
    let mut body = Vec::new();
    let answer = send(request, &mut |answer, part| {
        body.extend_from_slice(part);
        Ok(answer.is_good())
    })?;
    match answer.is_good() {
        true => Ok((answer, body)),
        false => bail!("HTTP status {}", answer.status),
    }
}
