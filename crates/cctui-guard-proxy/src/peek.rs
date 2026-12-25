//! Parsing the first bytes of a transparently-redirected connection to recover
//! the intended hostname: the SNI from a TLS `ClientHello`, or the `Host` header
//! from a plaintext HTTP request.

/// Takes fields off the front of a message; `None` once one runs past its end.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (field, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(field)
    }

    /// A big-endian number of `bytes` bytes.
    fn number(&mut self, bytes: usize) -> Option<usize> {
        Some(self.take(bytes)?.iter().fold(0, |n, &b| (n << 8) | usize::from(b)))
    }
}

/// Parses a TLS `ClientHello` record and returns the SNI server name, or `None`
/// if the data isn't a `ClientHello` or carries no SNI extension.
#[must_use]
pub fn extract_sni(data: &[u8]) -> Option<String> {
    read_sni(data).flatten()
}

/// The SNI name of a `ClientHello`, `Some(None)` when it carries none, and
/// `None` when it can't be read: a server may still find a name in it.
#[must_use]
#[allow(clippy::option_option)]
pub fn read_sni(data: &[u8]) -> Option<Option<String>> {
    let mut hello = Fields(data);
    // TLS record: type(1) version(2) length(2) fragment; 0x16 = Handshake
    if hello.number(1)? != 0x16 {
        return None;
    }
    hello.take(2)?;
    let len = hello.number(2)?;
    let mut hello = Fields(hello.take(len)?);
    // Handshake: type(1) length(3) body; 0x01 = ClientHello
    if hello.number(1)? != 0x01 {
        return None;
    }
    let len = hello.number(3)?;
    let mut hello = Fields(hello.take(len)?);

    // ClientHello: version(2) random(32) sessionID_len(1) sessionID
    //   cipher_suites_len(2) cipher_suites compression_len(1) compression
    //   extensions_len(2) extensions
    hello.take(2 + 32)?;
    for len_bytes in [1, 2, 1] {
        let len = hello.number(len_bytes)?;
        hello.take(len)?;
    }
    if hello.0.is_empty() {
        return Some(None);
    }
    let len = hello.number(2)?;
    let mut extensions = Fields(hello.take(len)?);
    if !hello.0.is_empty() {
        return None;
    }

    // Extensions: type(2) length(2) data; 0x0000 = server_name
    let mut server_name = None;
    while !extensions.0.is_empty() {
        let ext_type = extensions.number(2)?;
        let len = extensions.number(2)?;
        let ext_data = extensions.take(len)?;
        if ext_type == 0x0000 {
            if server_name.is_some() {
                return None;
            }
            server_name = Some(parse_sni_extension(ext_data)?);
        }
    }
    Some(server_name)
}

/// SNI extension: `list_length(2) [name_type(1) name_length(2) name]…`
fn parse_sni_extension(data: &[u8]) -> Option<String> {
    let mut names = Fields(data);
    if names.number(2)? != names.0.len() {
        return None;
    }
    let mut host = None;
    while !names.0.is_empty() {
        let name_type = names.number(1)?;
        let len = names.number(2)?;
        let name = names.take(len)?;
        // 0 = host_name
        if name_type == 0 {
            if host.is_some() {
                return None;
            }
            host = Some(String::from_utf8(name.to_vec()).ok()?);
        }
    }
    host
}

/// Parses the `Host` header from the start of a plaintext HTTP request. Returns
/// `None` if the data doesn't begin with an HTTP request-line or has no `Host`
/// header. The returned host has any port stripped (the transparent path
/// supplies the original-destination port).
#[must_use]
pub fn extract_http_host(data: &[u8]) -> Option<String> {
    const HP: &str = "host:";

    // Cheap guard: only treat this as HTTP if the first line is a request-line,
    // so we don't misread a binary protocol as HTTP.
    let first_line_end = data.iter().position(|&b| b == b'\n').unwrap_or(data.len());
    if !looks_like_http_request_line(&data[..first_line_end]) {
        return None;
    }

    let text = String::from_utf8_lossy(data);
    for line in text.split_inclusive('\n') {
        // A line still without its end may go on in the next packet.
        let line = line.strip_suffix('\n')?;
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            break; // end of headers
        }
        if line.get(..HP.len()).is_some_and(|name| name.eq_ignore_ascii_case(HP)) {
            let mut host = line[HP.len()..].trim().to_string();
            // Strip a port the client put in the Host header; a colon inside
            // the brackets of an IPv6 address starts none.
            if let Some(idx) = host.rfind(':').filter(|&i| !host[i..].contains(']')) {
                host.truncate(idx);
            }
            return Some(host);
        }
    }
    None
}

fn looks_like_http_request_line(line: &[u8]) -> bool {
    const METHODS: [&str; 9] =
        ["GET ", "POST ", "PUT ", "HEAD ", "DELETE ", "PATCH ", "OPTIONS ", "CONNECT ", "TRACE "];
    METHODS.iter().any(|m| line.len() >= m.len() && &line[..m.len()] == m.as_bytes())
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_http_host_cases() {
        let cases: [(&str, Option<&str>); 7] = [
            ("GET / HTTP/1.1\r\nHost: example.com\r\n\r\n", Some("example.com")),
            ("POST /x HTTP/1.1\r\nHost: example.com:8080\r\n\r\n", Some("example.com")),
            ("GET / HTTP/1.1\r\nhOsT:  foo.bar \r\n\r\n", Some("foo.bar")),
            ("GET / HTTP/1.1\r\nAccept: */*\r\n\r\n", None),
            // "é" spans the byte where the header name would end.
            ("GET / HTTP/1.1\r\nabcdé: x\r\nHost: foo.bar\r\n\r\n", Some("foo.bar")),
            ("\x16\x03\x01\x00\x50binarygarbage", None),
            ("", None),
        ];
        for (data, want) in cases {
            assert_eq!(
                extract_http_host(data.as_bytes()).as_deref(),
                want,
                "extract_http_host({data:?})"
            );
        }
    }

    /// Builds a minimal TLS `ClientHello` carrying a single SNI `host_name`, so we
    /// can assert `extract_sni` round-trips a real handshake shape.
    fn build_client_hello(server_name: &str) -> Vec<u8> {
        let sni = server_name.as_bytes();

        // server_name extension body: list_len(2) name_type(1) name_len(2) name
        let mut ext_body = Vec::new();
        let name_len = sni.len() as u16;
        let list_len = name_len + 3; // type(1)+len(2)+name
        ext_body.extend_from_slice(&list_len.to_be_bytes());
        ext_body.push(0); // host_name
        ext_body.extend_from_slice(&name_len.to_be_bytes());
        ext_body.extend_from_slice(sni);

        // extension: type(2)=0x0000 len(2) body
        let mut ext = Vec::new();
        ext.extend_from_slice(&0u16.to_be_bytes());
        ext.extend_from_slice(&(ext_body.len() as u16).to_be_bytes());
        ext.extend_from_slice(&ext_body);

        // ClientHello body
        let mut ch = Vec::new();
        ch.extend_from_slice(&[0x03, 0x03]); // version
        ch.extend_from_slice(&[0u8; 32]); // random
        ch.push(0); // session id len
        ch.extend_from_slice(&2u16.to_be_bytes()); // cipher suites len
        ch.extend_from_slice(&[0x00, 0x2f]); // one cipher suite
        ch.push(1); // compression methods len
        ch.push(0); // null compression
        ch.extend_from_slice(&(ext.len() as u16).to_be_bytes()); // extensions len
        ch.extend_from_slice(&ext);

        // Handshake: type(1)=0x01 len(3) body
        let mut hs = Vec::new();
        hs.push(0x01);
        let hs_len = ch.len() as u32;
        hs.extend_from_slice(&hs_len.to_be_bytes()[1..]); // 3 bytes
        hs.extend_from_slice(&ch);

        // Record: type(1)=0x16 version(2) len(2) fragment
        let mut rec = Vec::new();
        rec.push(0x16);
        rec.extend_from_slice(&[0x03, 0x01]);
        rec.extend_from_slice(&(hs.len() as u16).to_be_bytes());
        rec.extend_from_slice(&hs);
        rec
    }

    #[test]
    fn extract_sni_from_client_hello() {
        let hello = build_client_hello("example.com");
        assert_eq!(extract_sni(&hello).as_deref(), Some("example.com"));
    }

    #[test]
    fn extract_sni_rejects_non_handshake() {
        assert_eq!(extract_sni(b"GET / HTTP/1.1\r\n"), None);
        assert_eq!(extract_sni(b""), None);
        assert_eq!(extract_sni(&[0x16, 0x03]), None);
    }
}
