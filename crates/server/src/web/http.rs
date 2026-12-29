// SPDX-License-Identifier: MIT
//! The part of HTTP/1.1 the website needs: one small request per connection, one answer. HTTPS is the reverse
//! proxy's job.

use crate::core::net;
use std::collections::HashMap;
use std::io;
use std::net::IpAddr;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;

/// The most bytes of request line and headers.
const MAX_HEAD: usize = 8192;
/// The most bytes of a form.
const MAX_BODY: usize = 4096;
/// The most fields of a form.
const MAX_FIELDS: usize = 16;
const MAX_TARGET: usize = 2048;

/// Why a request got no further.
#[derive(Debug, PartialEq, Eq)]
pub enum Unread {
    /// The client is gone or not allowed: no answer.
    Silent,
    Refused(u16, &'static str),
}

impl From<io::Error> for Unread {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::InvalidData => Self::Refused(431, "The request headers are too large."),
            _ => Self::Silent,
        }
    }
}

const BAD: Unread = Unread::Refused(400, "Bad request.");

/// The request line and headers.
#[derive(Debug, Default)]
pub struct Head {
    pub method: String,
    pub path: String,
    pub query: HashMap<String, String>,
    headers: HashMap<String, String>,
}

impl Head {
    pub fn parse(head: &[u8]) -> Result<Self, Unread> {
        let head: String = head.iter().map(|&c| char::from(c)).collect(); // Latin-1
        let mut lines = head.split("\r\n");
        let mut words = lines.next().unwrap_or_default().split(' ');
        let (Some(method), Some(target), Some(version), None) =
            (words.next(), words.next(), words.next(), words.next())
        else {
            return Err(BAD);
        };
        if !version.starts_with("HTTP/1.") || target.len() > MAX_TARGET || !target.starts_with('/') {
            return Err(BAD);
        }
        let target = target.split('#').next().unwrap_or_default();
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let headers = lines.filter(|line| !line.is_empty()).map(|line| {
            let (name, value) = line.split_once(':').unwrap_or((line, ""));
            (name.trim().to_lowercase(), value.trim().to_owned())
        });
        Ok(Self {
            method: method.into(),
            path: path.into(),
            query: form(query).unwrap_or_default(),
            headers: headers.collect(),
        })
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }

    /// The first cookie of that name.
    pub fn cookie(&self, name: &str) -> &str {
        let cookies = self.header("cookie").unwrap_or_default().split(';');
        let mut pairs = cookies.filter_map(|cookie| cookie.trim().split_once('='));
        pairs.find(|(known, _)| *known == name).map_or("", |(_, value)| value)
    }

    /// The client's address: the peer, or what a reverse proxy on this machine says in X-Forwarded-For. Of IPv6 the
    /// network.
    pub fn client(&self, peer: IpAddr, proxy: bool) -> IpAddr {
        let forwarded = self.header("x-forwarded-for").unwrap_or_default();
        let last = forwarded.rsplit(',').next().unwrap_or_default().trim().parse();
        match if proxy && peer.is_loopback() { last.unwrap_or(peer) } else { peer }.to_canonical() {
            // A household has a whole network of these and could be another visitor each time.
            IpAddr::V6(ip) if !ip.is_loopback() => {
                let [a, b, c, d, ..] = ip.segments();
                IpAddr::from([a, b, c, d, 0, 0, 0, 0])
            }
            ip => ip,
        }
    }
}

/// A request a page answers.
pub struct Request {
    pub head: Head,
    /// The first value of each field that is not empty.
    pub form: HashMap<String, String>,
    pub ip: IpAddr,
}

impl Request {
    pub fn field(&self, name: &str) -> &str {
        self.form.get(name).map_or("", String::as_str)
    }

    pub fn query(&self, name: &str) -> &str {
        self.head.query.get(name).map_or("", String::as_str)
    }
}

/// Reads the head; it and the bytes after it.
pub async fn read_head(stream: &mut TcpStream) -> Result<(Head, Vec<u8>), Unread> {
    let (head, rest) = net::read_until(stream, b"", b"\r\n\r\n", MAX_HEAD).await?;
    if head.len() > MAX_HEAD {
        return Err(Unread::Refused(431, "The request headers are too large."));
    }
    Ok((Head::parse(&head)?, rest))
}

/// Reads a form.
pub async fn read_form(
    stream: &mut TcpStream,
    head: &Head,
    mut body: Vec<u8>,
) -> Result<HashMap<String, String>, Unread> {
    if head.header("transfer-encoding").is_some() {
        return Err(BAD);
    }
    let length: usize = head.header("content-length").unwrap_or("0").parse().map_err(|_| BAD)?;
    if length > MAX_BODY {
        return Err(Unread::Refused(413, "The form is too large."));
    }
    let have = body.len().min(length);
    body.resize(length, 0);
    stream.read_exact(&mut body[have..]).await?;
    std::str::from_utf8(&body).ok().and_then(form).ok_or(BAD)
}

/// `a=b&c=d`: the first value of each name. Fields without a value are left out; `None` for too many fields.
pub fn form(text: &str) -> Option<HashMap<String, String>> {
    if text.bytes().filter(|&c| c == b'&').count() >= MAX_FIELDS {
        return None;
    }
    let mut out = HashMap::new();
    for (name, value) in text.split('&').filter_map(|field| field.split_once('=')) {
        if !value.is_empty() {
            out.entry(unquote(name)).or_insert_with(|| unquote(value));
        }
    }
    Some(out)
}

/// A part of a URL as text.
pub fn unquote(text: &str) -> String {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&c, tail)) = rest.split_first() {
        let digit = |at: usize| tail.get(at).and_then(|&c| char::from(c).to_digit(16));
        rest = tail;
        match (c, digit(0), digit(1)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                rest = &tail[2..];
            }
            (b'+', ..) => out.push(b' '),
            _ => out.push(c),
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Text as a part of a URL.
pub fn quote(text: &str) -> String {
    text.bytes()
        .map(|c| match c {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' | b'/' => char::from(c).to_string(),
            _ => format!("%{c:02X}"),
        })
        .collect()
}

/// Text as a part of a page or of a quoted attribute.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            c => out.push(c),
        }
    }
    out
}

/// What the browser may load; the admin pages also allow the site's own script.
const CSP: &str = "default-src 'none'; img-src 'self'; style-src 'self'; form-action 'self'; \
                   frame-ancestors 'none'; base-uri 'none'";
const SCRIPT_CSP: &str = "default-src 'none'; img-src 'self'; style-src 'self'; script-src 'self'; \
                          form-action 'self'; frame-ancestors 'none'; base-uri 'none'";

pub fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        303 => "See Other",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        _ => "Internal Server Error",
    }
}

pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
    pub kind: &'static str,
    pub cache: bool,
    pub script: bool,
    pub headers: Vec<(&'static str, String)>,
}

impl Response {
    pub fn html(status: u16, body: String) -> Self {
        Self {
            status,
            body: body.into_bytes(),
            kind: "text/html; charset=utf-8",
            cache: false,
            script: false,
            headers: Vec::new(),
        }
    }

    pub fn file(body: &[u8], kind: &'static str) -> Self {
        Self { body: body.to_vec(), kind, cache: true, ..Self::html(200, String::new()) }
    }

    pub fn redirect(to: impl Into<String>) -> Self {
        let mut out = Self::html(303, String::new());
        out.headers.push(("Location", to.into()));
        out
    }

    /// The bytes on the wire. `secure`: the site is behind HTTPS.
    pub fn encode(&self, secure: bool) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\
             X-Content-Type-Options: nosniff\r\nReferrer-Policy: same-origin\r\nX-Frame-Options: DENY\r\n\
             Content-Security-Policy: {}\r\nCross-Origin-Opener-Policy: same-origin\r\nCache-Control: {}\r\n",
            self.status,
            reason(self.status),
            self.kind,
            self.body.len(),
            if self.script { SCRIPT_CSP } else { CSP },
            if self.cache { "public, max-age=86400" } else { "no-store" }
        );
        if secure {
            out.push_str("Strict-Transport-Security: max-age=31536000\r\n");
        }
        for (name, value) in &self.headers {
            out.push_str(&format!("{name}: {value}\r\n"));
        }
        out.push_str("\r\n");
        let mut out = out.into_bytes();
        out.extend_from_slice(&self.body);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heads() {
        let head = Head::parse(
            b"GET /account?done=name&x=&y=1%20+a&y=2#z HTTP/1.1\r\nHost: a\r\nCookie: a=1; b=2=3; a=4\r\n\
              X-Forwarded-For: 1.2.3.4, 5.6.7.8\r\n\r\n",
        )
        .unwrap();
        assert_eq!((head.method.as_str(), head.path.as_str()), ("GET", "/account"));
        assert_eq!(head.query.get("y").unwrap(), "1  a");
        assert!(!head.query.contains_key("x"));
        assert_eq!((head.cookie("a"), head.cookie("b"), head.cookie("c")), ("1", "2=3", ""));
        let (near, far): (IpAddr, IpAddr) = ("127.0.0.1".parse().unwrap(), "9.9.9.9".parse().unwrap());
        assert_eq!(head.client(near, true), "5.6.7.8".parse::<IpAddr>().unwrap());
        assert_eq!((head.client(near, false), head.client(far, true)), (near, far));
        for bad in ["GET /", "GET / HTTP/2", "GET / HTTP/1.1 x", "GET x HTTP/1.1", ""] {
            assert_eq!(Head::parse(bad.as_bytes()).unwrap_err(), BAD, "{bad}");
        }
    }

    #[test]
    fn forms_and_text() {
        assert_eq!(unquote("a%2Fb+%zz%"), "a/b %zz%");
        assert_eq!(unquote("%C3%A9%ff"), "\u{e9}\u{fffd}");
        assert!(form(&"a=1&".repeat(15)).is_some());
        assert!(form(&"a=1&".repeat(16)).is_none());
        assert_eq!(quote("a b/\u{e9}&"), "a%20b/%C3%A9%26");
        assert_eq!(escape("<a href='x'>\"&"), "&lt;a href=&#x27;x&#x27;&gt;&quot;&amp;");
    }
}
