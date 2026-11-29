//! Small helpers: URL escaping, HLS attribute parsing, ISO 8601 times and a
//! minimal JSON field reader (the two Twitch API responses we read are tiny).

pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Parses `KEY=value,KEY="quoted,value"` attribute lists used by HLS tags.
pub fn parse_attrs(s: &str) -> Vec<(String, String)> {
    let chars: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;

    while i < chars.len() {
        let key_start = i;
        while i < chars.len() && chars[i] != '=' && chars[i] != ',' {
            i += 1;
        }
        if i >= chars.len() || chars[i] != '=' {
            break;
        }
        let key: String = chars[key_start..i].iter().collect::<String>().trim().to_uppercase();
        i += 1;

        let mut value = String::new();
        if chars.get(i) == Some(&'"') {
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                value.push(chars[i]);
                i += 1;
            }
            i += 1;
        } else {
            while i < chars.len() && chars[i] != ',' {
                value.push(chars[i]);
                i += 1;
            }
        }
        if !key.is_empty() {
            out.push((key, value.trim().to_string()));
        }
        while i < chars.len() && chars[i] != ',' {
            i += 1;
        }
        i += 1;
    }

    out
}

pub fn attr<'a>(attrs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

/// Reads the first string value of `"key"` out of a JSON document, unescaping it.
pub fn json_string_field(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let mut from = 0;

    while let Some(rel) = json[from..].find(&needle) {
        let at = from + rel;
        let after = at + needle.len();
        let mut it = json[after..].chars().peekable();

        while matches!(it.peek(), Some(c) if c.is_whitespace()) {
            it.next();
        }
        if it.peek().copied() != Some(':') {
            from = after;
            continue;
        }
        it.next();
        while matches!(it.peek(), Some(c) if c.is_whitespace()) {
            it.next();
        }
        if it.peek().copied() != Some('"') {
            from = after;
            continue;
        }
        it.next();

        let mut out = String::new();
        let mut closed = false;
        while let Some(c) = it.next() {
            match c {
                '"' => {
                    closed = true;
                    break;
                }
                '\\' => match it.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('/') => out.push('/'),
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some('b') => out.push('\u{8}'),
                    Some('f') => out.push('\u{c}'),
                    Some('u') => {
                        let mut hex = String::new();
                        for _ in 0..4 {
                            if let Some(d) = it.next() {
                                hex.push(d);
                            }
                        }
                        if let Some(ch) =
                            u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32)
                        {
                            out.push(ch);
                        }
                    }
                    Some(other) => out.push(other),
                    None => break,
                },
                other => out.push(other),
            }
        }

        if closed {
            return Some(out);
        }
        from = after;
    }

    None
}

/// `2024-05-03T12:34:56.789Z` to seconds since the unix epoch.
pub fn iso8601_to_epoch(s: &str) -> Option<f64> {
    let s = s.trim().trim_end_matches('Z');
    let (date, time) = s.split_once('T')?;

    let mut d = date.split('-');
    let year: i64 = d.next()?.parse().ok()?;
    let month: i64 = d.next()?.parse().ok()?;
    let day: i64 = d.next()?.parse().ok()?;

    let mut t = time.split(':');
    let hour: i64 = t.next()?.parse().ok()?;
    let minute: i64 = t.next()?.parse().ok()?;
    let second: f64 = t.next().unwrap_or("0").parse().ok()?;

    let days = days_from_civil(year, month, day);
    Some(days as f64 * 86_400.0 + (hour * 3600 + minute * 60) as f64 + second)
}

// Howard Hinnant's days-from-civil.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn resolve_url(base: &str, uri: &str) -> String {
    if uri.starts_with("http://") || uri.starts_with("https://") {
        return uri.to_string();
    }
    let scheme_end = base.find("://").map(|i| i + 3).unwrap_or(0);
    let path_start = base[scheme_end..]
        .find('/')
        .map(|i| scheme_end + i)
        .unwrap_or(base.len());
    let origin = &base[..path_start];

    if uri.starts_with('/') {
        format!("{origin}{uri}")
    } else {
        match base[..base.len().saturating_sub(1)].rfind('/') {
            Some(i) => format!("{}/{}", &base[..i], uri),
            None => format!("{origin}/{uri}"),
        }
    }
}

/// Turns `https://www.twitch.tv/someone?x=1`, `someone` or `@someone` into `someone`.
pub fn normalize_channel(input: &str) -> Option<String> {
    let mut s = input.trim().to_string();
    if s.is_empty() {
        return None;
    }
    for prefix in ["https://", "http://"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.to_string();
            break;
        }
    }
    if let Some(rest) = s.strip_prefix("www.") {
        s = rest.to_string();
    }
    if let Some(rest) = s.strip_prefix("twitch.tv/") {
        s = rest.to_string();
    } else if s == "twitch.tv" {
        return None;
    }

    let cut = s
        .find(|c: char| matches!(c, '/' | '?' | '#' | ' ' | '\t'))
        .unwrap_or(s.len());
    let mut name = s[..cut].to_string();
    if let Some(rest) = name.strip_prefix('@') {
        name = rest.to_string();
    }
    let name = name.to_lowercase();

    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    Some(name)
}

/// A value good enough for Twitch's `p` (cache buster) query parameter.
pub fn request_id() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    nanos % 999_999
}

pub const UA: &str =
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels() {
        assert_eq!(normalize_channel("twitch.tv/Foo"), Some("foo".into()));
        assert_eq!(
            normalize_channel("https://www.twitch.tv/foo?x=1"),
            Some("foo".into())
        );
        assert_eq!(normalize_channel("@foo_bar"), Some("foo_bar".into()));
        assert_eq!(normalize_channel("  "), None);
        assert_eq!(normalize_channel("twitch.tv"), None);
    }

    #[test]
    fn json() {
        let body = r#"{"data":{"streamPlaybackAccessToken":{"signature":"ab\"c","value":"{\"adblock\":false}"}}}"#;
        assert_eq!(json_string_field(body, "signature"), Some("ab\"c".into()));
        assert_eq!(
            json_string_field(body, "value"),
            Some("{\"adblock\":false}".into())
        );
        assert_eq!(json_string_field(body, "nope"), None);
    }

    #[test]
    fn times() {
        assert_eq!(iso8601_to_epoch("1970-01-01T00:00:00.000Z"), Some(0.0));
        // 2024-05-03T12:34:56Z is 1714739696.
        let t = iso8601_to_epoch("2024-05-03T12:34:56.789Z").unwrap();
        assert!((t - 1_714_739_696.789).abs() < 0.01, "{t}");
    }

    #[test]
    fn attrs() {
        let a = parse_attrs(r#"BANDWIDTH=1234,CODECS="a,b",RESOLUTION=1920x1080"#);
        assert_eq!(attr(&a, "bandwidth"), Some("1234"));
        assert_eq!(attr(&a, "codecs"), Some("a,b"));
        assert_eq!(attr(&a, "resolution"), Some("1920x1080"));
    }
}
