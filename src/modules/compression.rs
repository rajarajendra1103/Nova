use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::rc::Rc;

use crate::diagnostics::Span;
use crate::modules::encoding::{base64_decode_bytes, base64_encode_bytes};
use crate::modules::hash::crc32;
use crate::runtime::{RuntimeError, RuntimeErrorKind, Value};

fn err(msg: impl Into<String>, span: Option<Span>) -> RuntimeError {
    RuntimeError::new(RuntimeErrorKind::ValueError, msg, span)
}

struct BitWriter {
    out: Vec<u8>,
    cur: u32,
    bits: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            cur: 0,
            bits: 0,
        }
    }

    fn write_bits_lsb(&mut self, val: u32, n: u8) {
        self.cur |= val << self.bits;
        self.bits += n;
        while self.bits >= 8 {
            self.out.push((self.cur & 0xff) as u8);
            self.cur >>= 8;
            self.bits -= 8;
        }
    }

    fn write_bits_msb(&mut self, code: u32, n: u8) {
        for i in (0..n).rev() {
            let bit = (code >> i) & 1;
            self.write_bits_lsb(bit, 1);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.out.push((self.cur & 0xff) as u8);
        }
        self.out
    }
}

fn write_fixed_litlen(bw: &mut BitWriter, sym: u16) {
    match sym {
        0..=143 => bw.write_bits_msb(0x30 + sym as u32, 8),
        144..=255 => bw.write_bits_msb(0x190 + (sym as u32 - 144), 9),
        256..=279 => bw.write_bits_msb(sym as u32 - 256, 7),
        280..=287 => bw.write_bits_msb(0xC0 + (sym as u32 - 280), 8),
        _ => {}
    }
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

/// Compress bytes using RFC 1951 DEFLATE (LZ77 + Fixed Huffman block BTYPE=01).
pub fn deflate_compress(input: &[u8]) -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.write_bits_lsb(1, 1); // BFINAL = 1
    bw.write_bits_lsb(1, 2); // BTYPE = 01 (fixed Huffman)

    let mut head: HashMap<[u8; 3], usize> = HashMap::new();
    let mut i = 0;
    while i < input.len() {
        let mut best_len = 0usize;
        let mut best_dist = 0usize;

        if i + 3 <= input.len() {
            let key = [input[i], input[i + 1], input[i + 2]];
            if let Some(&prev) = head.get(&key) {
                let dist = i - prev;
                if dist > 0 && dist <= 32768 {
                    let max_l = (input.len() - i).min(258);
                    let mut l = 0;
                    while l < max_l && input[prev + l] == input[i + l] {
                        l += 1;
                    }
                    if l >= 3 {
                        best_len = l;
                        best_dist = dist;
                    }
                }
            }
            head.insert(key, i);
        }

        if best_len >= 3 {
            let mut l_code = 28usize;
            for k in (0..29).rev() {
                if best_len as u16 >= LEN_BASE[k] {
                    l_code = k;
                    break;
                }
            }
            write_fixed_litlen(&mut bw, 257 + l_code as u16);
            if LEN_EXTRA[l_code] > 0 {
                bw.write_bits_lsb(
                    (best_len as u16 - LEN_BASE[l_code]) as u32,
                    LEN_EXTRA[l_code],
                );
            }

            let mut d_code = 0usize;
            for k in (0..30).rev() {
                if best_dist as u16 >= DIST_BASE[k] {
                    d_code = k;
                    break;
                }
            }
            bw.write_bits_msb(d_code as u32, 5);
            if DIST_EXTRA[d_code] > 0 {
                bw.write_bits_lsb(
                    (best_dist as u16 - DIST_BASE[d_code]) as u32,
                    DIST_EXTRA[d_code],
                );
            }
            for step in 1..best_len {
                if i + step + 3 <= input.len() {
                    head.insert(
                        [input[i + step], input[i + step + 1], input[i + step + 2]],
                        i + step,
                    );
                }
            }
            i += best_len;
        } else {
            write_fixed_litlen(&mut bw, input[i] as u16);
            i += 1;
        }
    }
    write_fixed_litlen(&mut bw, 256); // End of block
    bw.finish()
}

struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_buf: u32,
    bit_cnt: u8,
    span: Option<Span>,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8], span: Option<Span>) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_buf: 0,
            bit_cnt: 0,
            span,
        }
    }

    fn read_bits(&mut self, n: u8) -> Result<u32, RuntimeError> {
        while self.bit_cnt < n {
            let b = *self
                .data
                .get(self.byte_pos)
                .ok_or_else(|| err("unexpected end of DEFLATE stream", self.span))?;
            self.byte_pos += 1;
            self.bit_buf |= (b as u32) << self.bit_cnt;
            self.bit_cnt += 8;
        }
        let mask = if n == 32 { u32::MAX } else { (1_u32 << n) - 1 };
        let res = self.bit_buf & mask;
        self.bit_buf >>= n;
        self.bit_cnt -= n;
        Ok(res)
    }

    fn align_byte(&mut self) {
        let drop = self.bit_cnt % 8;
        self.bit_buf >>= drop;
        self.bit_cnt -= drop;
    }

    fn read_u16_aligned(&mut self) -> Result<u16, RuntimeError> {
        let lo = self.read_bits(8)?;
        let hi = self.read_bits(8)?;
        Ok((lo | (hi << 8)) as u16)
    }
}

struct HuffTable {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl HuffTable {
    fn from_lengths(lengths: &[u8], span: Option<Span>) -> Result<Self, RuntimeError> {
        let mut counts = [0_u16; 16];
        for &l in lengths {
            if l > 15 {
                return Err(err("invalid Huffman code length > 15", span));
            }
            if l > 0 {
                counts[l as usize] += 1;
            }
        }
        let mut offsets = [0_u16; 16];
        let mut total = 0_u16;
        for bits in 1..=15 {
            offsets[bits] = total;
            total += counts[bits];
        }
        let mut symbols = vec![0_u16; total as usize];
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let idx = offsets[len as usize] as usize;
                offsets[len as usize] += 1;
                symbols[idx] = sym as u16;
            }
        }
        Ok(Self { counts, symbols })
    }

    fn decode(&self, br: &mut BitReader<'_>) -> Result<u16, RuntimeError> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: i32 = 0;
        for len in 1..=15 {
            code |= br.read_bits(1)? as i32;
            let count = self.counts[len] as i32;
            if code - count < first {
                return Ok(self.symbols[(index + (code - first)) as usize]);
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        Err(err("invalid Huffman code in DEFLATE stream", br.span))
    }
}

fn fixed_tables(span: Option<Span>) -> Result<(HuffTable, HuffTable), RuntimeError> {
    let mut ll = vec![0_u8; 288];
    ll[..144].fill(8);
    ll[144..256].fill(9);
    ll[256..280].fill(7);
    ll[280..288].fill(8);
    let dist = vec![5_u8; 32];
    Ok((
        HuffTable::from_lengths(&ll, span)?,
        HuffTable::from_lengths(&dist, span)?,
    ))
}

const CL_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

fn dynamic_tables(br: &mut BitReader<'_>) -> Result<(HuffTable, HuffTable), RuntimeError> {
    let hlit = br.read_bits(5)? as usize + 257;
    let hdist = br.read_bits(5)? as usize + 1;
    let hclen = br.read_bits(4)? as usize + 4;
    let mut cl_lens = [0_u8; 19];
    for i in 0..hclen {
        cl_lens[CL_ORDER[i]] = br.read_bits(3)? as u8;
    }
    let cl_tab = HuffTable::from_lengths(&cl_lens, br.span)?;
    let total = hlit + hdist;
    let mut lens = Vec::with_capacity(total);
    while lens.len() < total {
        let sym = cl_tab.decode(br)?;
        match sym {
            0..=15 => lens.push(sym as u8),
            16 => {
                let prev = *lens
                    .last()
                    .ok_or_else(|| err("invalid repeat code 16 in DEFLATE header", br.span))?;
                let rep = 3 + br.read_bits(2)? as usize;
                lens.resize(lens.len() + rep, prev);
            }
            17 => {
                let rep = 3 + br.read_bits(3)? as usize;
                lens.resize(lens.len() + rep, 0);
            }
            18 => {
                let rep = 11 + br.read_bits(7)? as usize;
                lens.resize(lens.len() + rep, 0);
            }
            _ => return Err(err("invalid code-length symbol", br.span)),
        }
    }
    if lens.len() < total {
        return Err(err("truncated DEFLATE dynamic Huffman table", br.span));
    }
    Ok((
        HuffTable::from_lengths(&lens[..hlit], br.span)?,
        HuffTable::from_lengths(&lens[hlit..total], br.span)?,
    ))
}

/// Decompress an RFC 1951 DEFLATE stream supporting BTYPE 00, 01, and 10.
pub fn deflate_decompress(data: &[u8], span: Option<Span>) -> Result<Vec<u8>, RuntimeError> {
    let mut br = BitReader::new(data, span);
    let mut out = Vec::new();
    loop {
        let bfinal = br.read_bits(1)?;
        let btype = br.read_bits(2)?;
        match btype {
            0 => {
                br.align_byte();
                let len = br.read_u16_aligned()?;
                let nlen = br.read_u16_aligned()?;
                if len != !nlen {
                    return Err(err("corrupt stored DEFLATE block length", span));
                }
                for _ in 0..len {
                    out.push(br.read_bits(8)? as u8);
                }
            }
            1 | 2 => {
                let (ll_tab, dist_tab) = if btype == 1 {
                    fixed_tables(span)?
                } else {
                    dynamic_tables(&mut br)?
                };
                loop {
                    let sym = ll_tab.decode(&mut br)?;
                    if sym < 256 {
                        out.push(sym as u8);
                    } else if sym == 256 {
                        break;
                    } else {
                        let l_idx = (sym - 257) as usize;
                        if l_idx >= 29 {
                            return Err(err("invalid length symbol in DEFLATE stream", span));
                        }
                        let length =
                            LEN_BASE[l_idx] as usize + br.read_bits(LEN_EXTRA[l_idx])? as usize;
                        let d_sym = dist_tab.decode(&mut br)? as usize;
                        if d_sym >= 30 {
                            return Err(err("invalid distance symbol in DEFLATE stream", span));
                        }
                        let dist =
                            DIST_BASE[d_sym] as usize + br.read_bits(DIST_EXTRA[d_sym])? as usize;
                        if dist == 0 || dist > out.len() {
                            return Err(err("invalid back-reference distance in DEFLATE", span));
                        }
                        for _ in 0..length {
                            let b = out[out.len() - dist];
                            out.push(b);
                        }
                    }
                }
            }
            _ => return Err(err("reserved DEFLATE block type 11", span)),
        }
        if bfinal == 1 {
            break;
        }
    }
    Ok(out)
}

/// Compress bytes into RFC 1952 GZIP container.
pub fn gzip_compress_bytes(input: &[u8]) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 0x08, 0x00, 0, 0, 0, 0, 0x00, 0xff];
    out.extend_from_slice(&deflate_compress(input));
    out.extend_from_slice(&crc32(input).to_le_bytes());
    out.extend_from_slice(&(input.len() as u32).to_le_bytes());
    out
}

/// Decompress RFC 1952 GZIP container and verify CRC32 & ISIZE.
pub fn gzip_decompress_bytes(raw: &[u8], span: Option<Span>) -> Result<Vec<u8>, RuntimeError> {
    if raw.len() < 18 || raw[0] != 0x1f || raw[1] != 0x8b || raw[2] != 8 {
        return Err(err("invalid GZIP header", span));
    }
    let flags = raw[3];
    let mut pos = 10;
    if flags & 0x04 != 0 {
        if pos + 2 > raw.len() {
            return Err(err("truncated GZIP FEXTRA", span));
        }
        let xlen = u16::from_le_bytes([raw[pos], raw[pos + 1]]) as usize;
        pos += 2 + xlen;
    }
    if flags & 0x08 != 0 {
        while pos < raw.len() && raw[pos] != 0 {
            pos += 1;
        }
        pos += 1;
    }
    if flags & 0x10 != 0 {
        while pos < raw.len() && raw[pos] != 0 {
            pos += 1;
        }
        pos += 1;
    }
    if flags & 0x02 != 0 {
        pos += 2;
    }
    if pos + 8 > raw.len() {
        return Err(err("truncated GZIP stream", span));
    }
    let payload = &raw[pos..raw.len() - 8];
    let expected_crc = u32::from_le_bytes(raw[raw.len() - 8..raw.len() - 4].try_into().unwrap());
    let expected_len = u32::from_le_bytes(raw[raw.len() - 4..].try_into().unwrap());
    let decoded = deflate_decompress(payload, span)?;
    if crc32(&decoded) != expected_crc {
        return Err(err("GZIP CRC-32 mismatch", span));
    }
    if (decoded.len() as u32) != expected_len {
        return Err(err("GZIP length mismatch", span));
    }
    Ok(decoded)
}

fn write_zip_archive(path: &Path, entries: &[(String, Vec<u8>)]) -> Result<(), RuntimeError> {
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for (name, raw) in entries {
        let compressed = deflate_compress(raw);
        let (method, payload) = if compressed.len() < raw.len() {
            (8_u16, compressed)
        } else {
            (0_u16, raw.clone())
        };
        let c = crc32(raw);
        let nbytes = name.as_bytes();
        let lfh_offset = out.len() as u32;

        // Local file header
        out.extend_from_slice(&0x0403_4b50_u32.to_le_bytes());
        out.extend_from_slice(&20_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes()); // time/date
        out.extend_from_slice(&c.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        out.extend_from_slice(&(nbytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(nbytes);
        out.extend_from_slice(&payload);

        // Central directory header
        cd.extend_from_slice(&0x0201_4b50_u32.to_le_bytes());
        cd.extend_from_slice(&20_u16.to_le_bytes());
        cd.extend_from_slice(&20_u16.to_le_bytes());
        cd.extend_from_slice(&0_u16.to_le_bytes());
        cd.extend_from_slice(&method.to_le_bytes());
        cd.extend_from_slice(&0_u32.to_le_bytes());
        cd.extend_from_slice(&c.to_le_bytes());
        cd.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(nbytes.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0_u16.to_le_bytes());
        cd.extend_from_slice(&0_u16.to_le_bytes());
        cd.extend_from_slice(&0_u16.to_le_bytes());
        cd.extend_from_slice(&0_u16.to_le_bytes());
        cd.extend_from_slice(&0_u32.to_le_bytes());
        cd.extend_from_slice(&lfh_offset.to_le_bytes());
        cd.extend_from_slice(nbytes);
    }

    let cd_offset = out.len() as u32;
    let cd_size = cd.len() as u32;
    out.extend_from_slice(&cd);

    // End of central directory
    out.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());

    fs::write(path, out).map_err(|e| {
        RuntimeError::new(
            RuntimeErrorKind::FileError,
            format!("cannot write ZIP '{}': {}", path.display(), e),
            None,
        )
    })
}

fn read_zip_archive(
    path: &Path,
    span: Option<Span>,
) -> Result<Vec<(String, String)>, RuntimeError> {
    let raw = fs::read(path).map_err(|e| {
        RuntimeError::new(
            RuntimeErrorKind::FileError,
            format!("cannot read ZIP '{}': {}", path.display(), e),
            span,
        )
    })?;
    let mut eocd_pos = None;
    for i in (0..=raw.len().saturating_sub(22)).rev() {
        if raw[i..i + 4] == 0x0605_4b50_u32.to_le_bytes() {
            eocd_pos = Some(i);
            break;
        }
    }
    let eocd = eocd_pos.ok_or_else(|| err("invalid ZIP archive: missing EOCD", span))?;
    let total_entries = u16::from_le_bytes(raw[eocd + 10..eocd + 12].try_into().unwrap()) as usize;
    let mut pos = u32::from_le_bytes(raw[eocd + 16..eocd + 20].try_into().unwrap()) as usize;
    let mut files = Vec::with_capacity(total_entries);

    for _ in 0..total_entries {
        if pos + 46 > raw.len() || raw[pos..pos + 4] != 0x0201_4b50_u32.to_le_bytes() {
            return Err(err("corrupt ZIP central directory", span));
        }
        let method = u16::from_le_bytes(raw[pos + 10..pos + 12].try_into().unwrap());
        let expected_crc = u32::from_le_bytes(raw[pos + 16..pos + 20].try_into().unwrap());
        let comp_sz = u32::from_le_bytes(raw[pos + 20..pos + 24].try_into().unwrap()) as usize;
        let name_len = u16::from_le_bytes(raw[pos + 28..pos + 30].try_into().unwrap()) as usize;
        let extra_len = u16::from_le_bytes(raw[pos + 30..pos + 32].try_into().unwrap()) as usize;
        let cmt_len = u16::from_le_bytes(raw[pos + 32..pos + 34].try_into().unwrap()) as usize;
        let lfh_off = u32::from_le_bytes(raw[pos + 42..pos + 46].try_into().unwrap()) as usize;
        let name = String::from_utf8_lossy(&raw[pos + 46..pos + 46 + name_len]).into_owned();
        pos += 46 + name_len + extra_len + cmt_len;

        if lfh_off + 30 > raw.len() || raw[lfh_off..lfh_off + 4] != 0x0403_4b50_u32.to_le_bytes() {
            return Err(err("corrupt ZIP local file header", span));
        }
        let ln = u16::from_le_bytes(raw[lfh_off + 26..lfh_off + 28].try_into().unwrap()) as usize;
        let le = u16::from_le_bytes(raw[lfh_off + 28..lfh_off + 30].try_into().unwrap()) as usize;
        let data_start = lfh_off + 30 + ln + le;
        let comp_slice = raw
            .get(data_start..data_start + comp_sz)
            .ok_or_else(|| err("truncated ZIP entry payload", span))?;
        let plain = match method {
            0 => comp_slice.to_vec(),
            8 => deflate_decompress(comp_slice, span)?,
            other => {
                return Err(err(
                    format!("unsupported ZIP compression method {}", other),
                    span,
                ))
            }
        };
        if crc32(&plain) != expected_crc {
            return Err(err(format!("ZIP CRC-32 mismatch for '{}'", name), span));
        }
        let text = String::from_utf8(plain)
            .map_err(|e| err(format!("ZIP entry '{}' is not UTF-8: {}", name, e), span))?;
        files.push((name, text));
    }
    Ok(files)
}

fn resolve_rel(base_dir: &Path, raw: &str) -> std::path::PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base_dir.join(p)
    }
}

/// Dispatch `compression.*` built-in functions.
pub fn call_compression(
    fname: &str,
    args: &[Value],
    base_dir: &Path,
    span: Option<Span>,
) -> Result<Value, RuntimeError> {
    match fname {
        "crc32" => {
            if args.len() != 1 {
                return Err(err("compression.crc32(text) expects 1 argument", span));
            }
            let Value::S(ref s) = args[0] else {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "compression.crc32() expects string",
                    span,
                ));
            };
            Ok(Value::Ig(crc32(s.as_bytes()) as i64))
        }
        "gzip_compress" | "deflate_b64" => {
            if args.len() != 1 {
                return Err(err(
                    format!("compression.{}(text) expects 1 argument", fname),
                    span,
                ));
            }
            let Value::S(ref s) = args[0] else {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    format!("compression.{}() expects string", fname),
                    span,
                ));
            };
            let bytes = if fname == "gzip_compress" {
                gzip_compress_bytes(s.as_bytes())
            } else {
                deflate_compress(s.as_bytes())
            };
            Ok(Value::S(base64_encode_bytes(&bytes)))
        }
        "gzip_decompress" | "inflate_b64" => {
            if args.len() != 1 {
                return Err(err(
                    format!("compression.{}(b64) expects 1 argument", fname),
                    span,
                ));
            }
            let Value::S(ref b64) = args[0] else {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    format!("compression.{}() expects base64 string", fname),
                    span,
                ));
            };
            let raw = base64_decode_bytes(b64, span)?;
            let plain = if fname == "gzip_decompress" {
                gzip_decompress_bytes(&raw, span)?
            } else {
                deflate_decompress(&raw, span)?
            };
            let text = String::from_utf8(plain)
                .map_err(|e| err(format!("decompressed data is not UTF-8: {}", e), span))?;
            Ok(Value::S(text))
        }
        "zip_write" => {
            if args.len() != 2 {
                return Err(err(
                    "compression.zip_write(path, files_map) expects 2 arguments",
                    span,
                ));
            }
            let Value::S(ref path_str) = args[0] else {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "zip_write() path must be string",
                    span,
                ));
            };
            let Value::Map(ref pairs) = args[1] else {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "zip_write() files must be map[s, s]",
                    span,
                ));
            };
            let entries: Vec<(String, Vec<u8>)> = pairs
                .borrow()
                .iter()
                .map(|(k, v)| (k.format_display(), v.format_display().into_bytes()))
                .collect();
            write_zip_archive(&resolve_rel(base_dir, path_str), &entries)?;
            Ok(Value::Void)
        }
        "zip_read" => {
            if args.len() != 1 {
                return Err(err("compression.zip_read(path) expects 1 argument", span));
            }
            let Value::S(ref path_str) = args[0] else {
                return Err(RuntimeError::new(
                    RuntimeErrorKind::TypeError,
                    "zip_read() path must be string",
                    span,
                ));
            };
            let files = read_zip_archive(&resolve_rel(base_dir, path_str), span)?;
            let mapped = files
                .into_iter()
                .map(|(k, v)| (Value::S(k), Value::S(v)))
                .collect();
            Ok(Value::Map(Rc::new(RefCell::new(mapped))))
        }
        other => Err(RuntimeError::new(
            RuntimeErrorKind::NameError,
            format!("compression has no function '{}'", other),
            span,
        )),
    }
}
