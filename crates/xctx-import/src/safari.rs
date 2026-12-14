//! Safari: `Cookies.binarycookies`, a big-endian page index over little-endian cookie records. The folder is
//! protected, so reading it needs Full Disk Access.

use std::path::{Path, PathBuf};

use xctx_browser::Cookie;

use crate::Error;

/// Seconds between the Unix epoch (1970) and the Mac epoch (2001) used by the file.
const MAC_EPOCH: f64 = 978_307_200.0;

/// Safari's cookie file, if Safari has been used. The file itself is behind Full Disk Access, so it is
/// found by its container folder and a refused read is reported as missing access.
pub(crate) fn detect(home: &Path) -> Option<PathBuf> {
    let container = home.join("Library/Containers/com.apple.Safari");
    container
        .exists()
        .then(|| container.join("Data/Library/Cookies/Cookies.binarycookies"))
}

pub(crate) fn read(path: &Path) -> Result<Vec<Cookie>, Error> {
    parse(&std::fs::read(path)?)
}

fn be32(data: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize)
}

fn le32(data: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// Every cookie in a `binarycookies` file. Corrupt records are skipped; a file that is not one is an error.
pub(crate) fn parse(data: &[u8]) -> Result<Vec<Cookie>, Error> {
    if data.get(..4) != Some(b"cook") {
        return Err(Error::Format("not a binarycookies file"));
    }
    let pages = be32(data, 4).ok_or(Error::Format("truncated"))?;
    let mut offset = 8 + pages.checked_mul(4).ok_or(Error::Format("truncated"))?;
    let mut cookies = Vec::new();
    for page in 0..pages {
        let size = be32(data, 8 + page * 4).ok_or(Error::Format("truncated"))?;
        let Some(bytes) = data.get(offset..offset.saturating_add(size)) else {
            break;
        };
        parse_page(bytes, &mut cookies);
        offset += size;
    }
    Ok(cookies)
}

fn parse_page(page: &[u8], out: &mut Vec<Cookie>) {
    if page.get(..4) != Some(&[0, 0, 1, 0]) {
        return;
    }
    let Some(count) = le32(page, 4) else { return };
    for index in 0..count.min(page.len() / 4) {
        if let Some(cookie) = le32(page, 8 + index * 4)
            .and_then(|at| page.get(at..))
            .and_then(record)
        {
            out.push(cookie);
        }
    }
}

fn record(bytes: &[u8]) -> Option<Cookie> {
    let flags = le32(bytes, 8)?;
    let text = |at: usize| {
        let start = le32(bytes, at)?;
        let tail = bytes.get(start..)?;
        let end = tail.iter().position(|&b| b == 0)?;
        String::from_utf8(tail[..end].to_vec()).ok()
    };
    let expiry = f64::from_le_bytes(bytes.get(40..48)?.try_into().ok()?);
    Some(Cookie {
        domain: text(16)?,
        name: text(20)?,
        path: text(24)?,
        value: text(28)?,
        secure: flags & 1 != 0,
        http_only: flags & 4 != 0,
        expires: (expiry > 0.0).then_some((expiry + MAC_EPOCH) as i64),
    })
}

#[cfg(test)]
mod tests {
    use super::{MAC_EPOCH, parse};

    /// One page holding one cookie, built by hand in the file's layout.
    fn file(
        domain: &str,
        name: &str,
        path: &str,
        value: &str,
        flags: u32,
        mac_expiry: f64,
    ) -> Vec<u8> {
        let strings = [domain, name, path, value];
        let mut record = vec![0u8; 56];
        let mut at = 56u32;
        let mut offsets = Vec::new();
        let mut tail = Vec::new();
        for s in strings {
            offsets.push(at);
            tail.extend_from_slice(s.as_bytes());
            tail.push(0);
            at += s.len() as u32 + 1;
        }
        record[0..4].copy_from_slice(&(at).to_le_bytes());
        record[8..12].copy_from_slice(&flags.to_le_bytes());
        for (i, o) in offsets.iter().enumerate() {
            record[16 + i * 4..20 + i * 4].copy_from_slice(&o.to_le_bytes());
        }
        record[40..48].copy_from_slice(&mac_expiry.to_le_bytes());
        record.extend(tail);
        let mut page = vec![0, 0, 1, 0];
        page.extend_from_slice(&1u32.to_le_bytes());
        page.extend_from_slice(&16u32.to_le_bytes());
        page.extend_from_slice(&[0; 4]);
        page.extend(record);
        let mut out = b"cook".to_vec();
        out.extend_from_slice(&1u32.to_be_bytes());
        out.extend_from_slice(&(page.len() as u32).to_be_bytes());
        out.extend(page);
        out
    }

    #[test]
    fn a_cookie_record_is_read_with_its_flags_and_expiry() {
        let data = file(".example.com", "sid", "/", "tok", 5, 1_000.0);
        let cookies = parse(&data).unwrap();
        assert_eq!(cookies.len(), 1);
        let c = &cookies[0];
        assert_eq!(
            (
                c.domain.as_str(),
                c.name.as_str(),
                c.path.as_str(),
                c.value.as_str()
            ),
            (".example.com", "sid", "/", "tok")
        );
        assert!(c.secure && c.http_only);
        assert_eq!(c.expires, Some((1_000.0 + MAC_EPOCH) as i64));
    }

    #[test]
    fn damaged_files_are_errors_or_empty_never_panics() {
        assert!(parse(b"nope").is_err());
        assert!(parse(b"cook").is_err());
        let mut data = file(".a.com", "n", "/", "v", 0, 0.0);
        data.truncate(data.len() - 20);
        assert!(parse(&data).is_ok());
        for cut in 0..data.len() {
            let _ = parse(&data[..cut]);
        }
    }
}
