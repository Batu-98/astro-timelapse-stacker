//! Minimal NumPy `.npy` reader and writer (versions 1.0, 2.0, 3.0).

use std::io::Write;
use std::path::Path;

const MAGIC: &[u8; 6] = b"\x93NUMPY";

/// Parsed view of a NumPy `.npy` array.
pub struct NpyArray<'a> {
    pub descr: String,
    pub shape: Vec<usize>,
    pub data: &'a [u8],
}

/// Parse an `.npy` buffer without copying the payload data.
pub fn read_npy(bytes: &[u8]) -> Result<NpyArray<'_>, String> {
    if bytes.len() < 8 || &bytes[..6] != MAGIC {
        return Err("invalid npy magic".to_string());
    }
    let major = bytes[6];
    let minor = bytes[7];
    let (header_start, header_len) = match (major, minor) {
        (1, 0) => {
            if bytes.len() < 10 {
                return Err("truncated npy header length".to_string());
            }
            (10usize, u16::from_le_bytes([bytes[8], bytes[9]]) as usize)
        }
        (2, 0) | (3, 0) => {
            if bytes.len() < 12 {
                return Err("truncated npy header length".to_string());
            }
            (
                12usize,
                u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize,
            )
        }
        _ => return Err(format!("unsupported npy version {major}.{minor}")),
    };
    let header_end = header_start
        .checked_add(header_len)
        .ok_or_else(|| "npy header length overflow".to_string())?;
    if header_end > bytes.len() {
        return Err("truncated npy header".to_string());
    }
    let header = std::str::from_utf8(&bytes[header_start..header_end])
        .map_err(|e| format!("invalid npy header encoding: {e}"))?;
    let (descr, fortran_order, shape) = parse_header_dict(header)?;
    if fortran_order {
        return Err("fortran_order arrays are not supported".to_string());
    }
    Ok(NpyArray {
        descr,
        shape,
        data: &bytes[header_end..],
    })
}

/// Write raw bytes as a version 1.0 `.npy` file with a 64-byte aligned header.
pub fn write_npy(path: &Path, descr: &str, shape: &[usize], data: &[u8]) -> std::io::Result<()> {
    let shape_str = match shape {
        [] => "()".to_string(),
        [n] => format!("({n},)"),
        dims => {
            let joined = dims
                .iter()
                .map(|d| d.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            format!("({joined})")
        }
    };
    let body = format!("{{'descr': {descr}, 'fortran_order': False, 'shape': {shape_str}, }}");
    let total = 10 + body.len() + 1;
    let rem = total % 64;
    let pad = if rem == 0 { 0 } else { 64 - rem };
    let header_len = body.len() + pad + 1;
    if header_len > u16::MAX as usize {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "npy header exceeds u16::MAX bytes",
        ));
    }
    let mut file = std::fs::File::create(path)?;
    file.write_all(MAGIC)?;
    file.write_all(&[1u8, 0u8])?;
    file.write_all(&(header_len as u16).to_le_bytes())?;
    file.write_all(body.as_bytes())?;
    for _ in 0..pad {
        file.write_all(b" ")?;
    }
    file.write_all(b"\n")?;
    file.write_all(data)?;
    Ok(())
}

fn parse_header_dict(header: &str) -> Result<(String, bool, Vec<usize>), String> {
    let bytes = header.as_bytes();
    let mut pos = skip_ws(bytes, 0);
    if bytes.get(pos) != Some(&b'{') {
        return Err("npy header is not a dict".to_string());
    }
    pos += 1;

    let mut descr: Option<String> = None;
    let mut fortran_order: Option<bool> = None;
    let mut shape: Option<Vec<usize>> = None;

    loop {
        pos = skip_ws(bytes, pos);
        match bytes.get(pos) {
            Some(&b'}') => break,
            Some(&b',') => {
                pos += 1;
                continue;
            }
            Some(&b'\'') | Some(&b'"') => {}
            _ => return Err("malformed npy header dict".to_string()),
        }
        let (key_raw, next) = parse_quoted(bytes, pos)?;
        let key = &key_raw[1..key_raw.len() - 1];
        pos = skip_ws(bytes, next);
        if bytes.get(pos) != Some(&b':') {
            return Err(format!("missing ':' after header key '{key}'"));
        }
        pos = skip_ws(bytes, pos + 1);
        match key {
            "descr" => {
                let (val, next) = match bytes.get(pos) {
                    Some(&b'\'') | Some(&b'"') => parse_quoted(bytes, pos)?,
                    Some(&b'[') => parse_bracketed(bytes, pos)?,
                    _ => return Err("invalid descr value in npy header".to_string()),
                };
                descr = Some(val.to_string());
                pos = next;
            }
            "fortran_order" => {
                if bytes[pos..].starts_with(b"False") {
                    fortran_order = Some(false);
                    pos += 5;
                } else if bytes[pos..].starts_with(b"True") {
                    fortran_order = Some(true);
                    pos += 4;
                } else {
                    return Err("invalid fortran_order value in npy header".to_string());
                }
            }
            "shape" => {
                let (dims, next) = parse_shape(bytes, pos)?;
                shape = Some(dims);
                pos = next;
            }
            _ => return Err(format!("unexpected header key '{key}'")),
        }
    }

    let descr = descr.ok_or_else(|| "missing descr in npy header".to_string())?;
    let fortran_order =
        fortran_order.ok_or_else(|| "missing fortran_order in npy header".to_string())?;
    let shape = shape.ok_or_else(|| "missing shape in npy header".to_string())?;
    Ok((descr, fortran_order, shape))
}

fn skip_ws(bytes: &[u8], mut pos: usize) -> usize {
    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    pos
}

fn parse_quoted(bytes: &[u8], start: usize) -> Result<(&str, usize), String> {
    let quote = bytes[start];
    let mut pos = start + 1;
    while pos < bytes.len() {
        if bytes[pos] == b'\\' {
            pos += 2;
            continue;
        }
        if bytes[pos] == quote {
            let s = std::str::from_utf8(&bytes[start..=pos])
                .map_err(|e| format!("invalid utf-8 in quoted value: {e}"))?;
            return Ok((s, pos + 1));
        }
        pos += 1;
    }
    Err("unterminated string in npy header".to_string())
}

fn parse_bracketed(bytes: &[u8], start: usize) -> Result<(&str, usize), String> {
    let mut depth = 0usize;
    let mut pos = start;
    while pos < bytes.len() {
        match bytes[pos] {
            b'\'' | b'"' => {
                let (_, next) = parse_quoted(bytes, pos)?;
                pos = next;
                continue;
            }
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    let s = std::str::from_utf8(&bytes[start..=pos])
                        .map_err(|e| format!("invalid utf-8 in descr list: {e}"))?;
                    return Ok((s, pos + 1));
                }
            }
            _ => {}
        }
        pos += 1;
    }
    Err("unterminated descr list in npy header".to_string())
}

fn parse_shape(bytes: &[u8], start: usize) -> Result<(Vec<usize>, usize), String> {
    if bytes.get(start) != Some(&b'(') {
        return Err("shape is not a tuple in npy header".to_string());
    }
    let mut pos = start + 1;
    let mut dims = Vec::new();
    loop {
        pos = skip_ws(bytes, pos);
        match bytes.get(pos) {
            Some(&b')') => return Ok((dims, pos + 1)),
            Some(&b',') => {
                pos += 1;
            }
            Some(c) if c.is_ascii_digit() => {
                let num_start = pos;
                while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                    pos += 1;
                }
                let text = std::str::from_utf8(&bytes[num_start..pos])
                    .map_err(|e| format!("invalid shape integer: {e}"))?;
                let val = text
                    .parse::<usize>()
                    .map_err(|e| format!("invalid shape integer '{text}': {e}"))?;
                dims.push(val);
            }
            _ => return Err("malformed shape tuple in npy header".to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("tlstack_npy_{name}_{}_{nanos}.npy", std::process::id()))
    }

    #[test]
    fn round_trip() {
        let path = temp_path("rt");
        let data: Vec<u8> = (0i64..5).flat_map(|v| v.to_le_bytes()).collect();
        write_npy(&path, "'<i8'", &[5], &data).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let arr = read_npy(&bytes).unwrap();
        assert_eq!(arr.descr, "'<i8'");
        assert_eq!(arr.shape, vec![5]);
        assert_eq!(arr.data, data.as_slice());

        let header_len = u16::from_le_bytes([bytes[8], bytes[9]]) as usize;
        assert_eq!((10 + header_len) % 64, 0);

        let struct_path = temp_path("struct");
        let descr = "[('x', '<f4'), ('y', '<f4')]";
        let payload = [1.0f32, 2.0f32]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>();
        write_npy(&struct_path, descr, &[1], &payload).unwrap();
        let sbytes = std::fs::read(&struct_path).unwrap();
        let _ = std::fs::remove_file(&struct_path);
        let sarr = read_npy(&sbytes).unwrap();
        assert_eq!(sarr.descr, descr);
        assert_eq!(sarr.shape, vec![1]);
        assert_eq!(sarr.data, payload.as_slice());
    }

    #[test]
    fn truncated_header_err() {
        let mut buf = Vec::new();
        buf.extend_from_slice(MAGIC);
        buf.extend_from_slice(&[1, 0]);
        buf.extend_from_slice(&128u16.to_le_bytes());
        buf.extend_from_slice(b"{'descr': '<i8', ");
        assert!(read_npy(&buf).is_err());
    }

    #[test]
    fn fortran_order_true_err() {
        let header = b"{'descr': '<i8', 'fortran_order': True, 'shape': (2,), }\n";
        let mut buf = Vec::new();
        buf.extend_from_slice(MAGIC);
        buf.extend_from_slice(&[1, 0]);
        buf.extend_from_slice(&(header.len() as u16).to_le_bytes());
        buf.extend_from_slice(header);
        assert!(read_npy(&buf).is_err());
    }

    #[test]
    fn bad_magic_err() {
        assert!(read_npy(b"\x93WRONG\x01\x00\x00\x00").is_err());
    }
}
