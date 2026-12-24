//! The archive formats Import folder and Export project need. No crate for them is vendored, so they are written here:
//! tarfile's PAX writer as Python 3.14 runs it (what copy_in hands the guest's tar), a reader for the guest's `tar -cf -` stream
//! that follows tarfile's stream mode, and zipfile's writer for a seekable file. Entries are DEFLATE, as ZIP_DEFLATED is, but
//! coded with fixed-Huffman or stored blocks instead of zlib level 3, so an archive holds the same files and is somewhat larger.
use std::io::{self, Read, Seek, SeekFrom, Write};

// ---- zlib.crc32 ----
fn crc_table() -> &'static [u32; 256] {
    static T: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, v) in t.iter_mut().enumerate() { let mut c = i as u32; for _ in 0..8 { c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 } } *v = c }
        t
    })
}
pub fn crc32(crc: u32, data: &[u8]) -> u32 {
    let t = crc_table();
    let mut c = !crc;
    for &b in data { c = t[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8) }
    !c
}

// ---- DEFLATE (RFC 1951): LZ77 over a 32 KiB window, each 32 KiB of input one fixed-Huffman or stored block ----
const LBASE: [u16; 29] = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEXTRA: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DBASE: [u16; 30] = [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577];
const DEXTRA: [u8; 30] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];
const WINDOW: usize = 32768;
const CHUNK: usize = 32768;
const NONE: u32 = u32::MAX;

fn rev(mut c: u32, n: u32) -> u32 { let mut r = 0; for _ in 0..n { r = (r << 1) | (c & 1); c >>= 1 } r }
/// The fixed code of a literal/length symbol, bit-reversed for LSB-first output, and its length.
fn fixed(sym: usize) -> (u32, u32) {
    let (code, len) = match sym { 0..=143 => (0x30 + sym, 8), 144..=255 => (0x190 + sym - 144, 9), 256..=279 => (sym - 256, 7), _ => (0xC0 + sym - 280, 8) };
    (rev(code as u32, len), len)
}
fn len_index(l: u16) -> usize { LBASE.iter().rposition(|&b| b <= l).unwrap() }
fn dist_index(d: u16) -> usize { DBASE.iter().rposition(|&b| b <= d).unwrap() }
fn hash(b: &[u8]) -> usize { ((b[0] as u32 | (b[1] as u32) << 8 | (b[2] as u32) << 16).wrapping_mul(0x9E37_79B1) >> 17) as usize }

/// Literals as (byte, 0) and matches as (length, distance) for buf[start..], with buf[..start] as history.
fn lz77(buf: &[u8], start: usize) -> Vec<(u16, u16)> {
    const MAX_CHAIN: usize = 32; const NICE: usize = 32; // zlib level 3's chain and nice lengths
    let mut head = vec![NONE; 1 << 15];
    let mut prev = vec![NONE; buf.len()];
    let insert = |p: usize, head: &mut [u32], prev: &mut [u32]| if p + 3 <= buf.len() { let h = hash(&buf[p..]); prev[p] = head[h]; head[h] = p as u32 };
    for p in 0..start { insert(p, &mut head, &mut prev) }
    let mut out = Vec::with_capacity(buf.len() - start);
    let mut p = start;
    while p < buf.len() {
        let max = (buf.len() - p).min(258);
        let (mut best, mut dist) = (0usize, 0usize);
        if max >= 3 {
            let (mut c, mut chain) = (head[hash(&buf[p..])], MAX_CHAIN);
            while c != NONE && chain > 0 {
                let c0 = c as usize;
                if p - c0 > WINDOW { break }
                let l = buf[c0..].iter().zip(&buf[p..p + max]).take_while(|(a, b)| a == b).count();
                if l > best { best = l; dist = p - c0; if l >= NICE || l == max { break } }
                c = prev[c0]; chain -= 1;
            }
        }
        if best >= 3 {
            out.push((best as u16, dist as u16));
            for q in p..p + best { insert(q, &mut head, &mut prev) }
            p += best;
        } else {
            out.push((buf[p] as u16, 0));
            insert(p, &mut head, &mut prev);
            p += 1;
        }
    }
    out
}

/// zlib.compressobj(wbits=-15): raw DEFLATE. write() takes input, take() hands over the bytes coded so far.
#[derive(Default)]
pub struct Deflate { bits: u64, n: u32, hist: Vec<u8>, pending: Vec<u8>, buf: Vec<u8> }
impl Deflate {
    pub fn new() -> Deflate { Deflate::default() }
    fn put(&mut self, v: u32, n: u32) {
        self.bits |= (v as u64) << self.n; self.n += n;
        while self.n >= 8 { self.buf.push(self.bits as u8); self.bits >>= 8; self.n -= 8 }
    }
    fn align(&mut self) { if self.n > 0 { self.put(0, 8 - self.n) } }
    pub fn write(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            let take = (CHUNK - self.pending.len()).min(data.len());
            self.pending.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.pending.len() == CHUNK { self.block() }
        }
    }
    /// The last block: what is pending, then an empty final block, padded to a byte.
    pub fn finish(&mut self) {
        if !self.pending.is_empty() { self.block() }
        self.put(3, 3); self.put(0, 7);
        self.align();
    }
    pub fn take(&mut self) -> Vec<u8> { std::mem::take(&mut self.buf) }
    fn block(&mut self) {
        let start = self.hist.len();
        let mut buf = std::mem::take(&mut self.hist);
        buf.extend_from_slice(&self.pending);
        self.pending.clear();
        let syms = lz77(&buf, start);
        let mut cost: u64 = 3 + 7;
        for &(a, d) in &syms {
            cost += if d == 0 { if a < 144 { 8 } else { 9 } } else {
                let (li, di) = (len_index(a), dist_index(d));
                (if li < 23 { 7 } else { 8 }) + LEXTRA[li] as u64 + 5 + DEXTRA[di] as u64
            };
        }
        let raw = buf.len() - start;
        let stored = 3 + ((8 - (self.n + 3) % 8) % 8) as u64 + 32 + 8 * raw as u64;
        if cost <= stored {
            self.put(2, 3);
            for &(a, d) in &syms {
                if d == 0 { let (c, n) = fixed(a as usize); self.put(c, n); continue }
                let (li, di) = (len_index(a), dist_index(d));
                let (c, n) = fixed(257 + li); self.put(c, n); self.put((a - LBASE[li]) as u32, LEXTRA[li] as u32);
                self.put(rev(di as u32, 5), 5); self.put((d - DBASE[di]) as u32, DEXTRA[di] as u32);
            }
            let (c, n) = fixed(256); self.put(c, n);
        } else {
            self.put(0, 3); self.align();
            let len = raw as u16;
            self.buf.extend_from_slice(&len.to_le_bytes()); self.buf.extend_from_slice(&(!len).to_le_bytes());
            self.buf.extend_from_slice(&buf[start..]);
        }
        let keep = buf.len().saturating_sub(WINDOW);
        buf.drain(..keep);
        self.hist = buf;
    }
}

// ---- zipfile.ZipFile(open(path, 'xb'), 'w', ZIP_DEFLATED): entries opened with z.open(name, 'w') ----
const ZIP64_LIMIT: u64 = (1 << 31) - 1;
struct Item { name: Vec<u8>, flags: u16, crc: u32, csize: u64, size: u64, offset: u64, time: u16, date: u16 }
fn local(i: &Item) -> Vec<u8> {
    // ZipInfo(name): 1980-01-01 00:00:00 unless writestr dated it, version 2.0, no extra field. Sizes are 0 until the entry is closed.
    let mut h = b"PK\x03\x04".to_vec();
    h.extend([20, 0]); h.extend(i.flags.to_le_bytes()); h.extend(8u16.to_le_bytes()); h.extend(i.time.to_le_bytes()); h.extend(i.date.to_le_bytes());
    h.extend(i.crc.to_le_bytes()); h.extend((i.csize as u32).to_le_bytes()); h.extend((i.size as u32).to_le_bytes());
    h.extend((i.name.len() as u16).to_le_bytes()); h.extend(0u16.to_le_bytes()); h.extend(&i.name);
    h
}
pub struct Zip<F: Write + Seek> { f: F, pos: u64, items: Vec<Item>, cur: Option<(Item, Deflate)> }
impl<F: Write + Seek> Zip<F> {
    pub fn new(f: F) -> Zip<F> { Zip { f, pos: 0, items: vec![], cur: None } }
    fn out(&mut self, b: &[u8]) -> io::Result<()> { self.f.write_all(b)?; self.pos += b.len() as u64; Ok(()) }
    /// z.open(name, 'w'). The name is stored as ASCII, or as UTF-8 with flag bit 11.
    pub fn begin(&mut self, name: &str) -> io::Result<()> { self.begin_at(name, 0, 0x21) }
    /// z.writestr(name, data): the entry carries the local time it was written, in DOS form.
    pub fn writestr(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        let t = crate::localtime(crate::unix());
        let date = (((t[0] - 1980).max(0) as u16) << 9) | ((t[1] as u16) << 5) | t[2] as u16;
        let time = ((t[3] as u16) << 11) | ((t[4] as u16) << 5) | (t[5] as u16 / 2);
        self.begin_at(name, time, date)?;
        self.write(data)?;
        self.end()
    }
    pub fn begin_at(&mut self, name: &str, time: u16, date: u16) -> io::Result<()> {
        self.end()?;
        let item = Item { name: name.as_bytes().to_vec(), flags: if name.is_ascii() { 0 } else { 0x800 }, crc: 0, csize: 0, size: 0, offset: self.pos, time, date };
        let h = local(&item);
        self.out(&h)?;
        self.cur = Some((item, Deflate::new()));
        Ok(())
    }
    pub fn write(&mut self, data: &[u8]) -> io::Result<()> {
        let Some((item, z)) = self.cur.as_mut() else { return Err(io::Error::other("No entry is open.")) };
        item.crc = crc32(item.crc, data); item.size += data.len() as u64;
        z.write(data);
        let b = z.take();
        item.csize += b.len() as u64;
        self.out(&b)
    }
    /// The entry's close: flush the coder, then seek back and write its header again with the CRC and sizes.
    pub fn end(&mut self) -> io::Result<()> {
        let Some((mut item, mut z)) = self.cur.take() else { return Ok(()) };
        z.finish();
        let b = z.take();
        item.csize += b.len() as u64;
        self.out(&b)?;
        if item.size > ZIP64_LIMIT { return Err(io::Error::other("File size too large, try using force_zip64")) }
        if item.csize > ZIP64_LIMIT { return Err(io::Error::other("Compressed size too large, try using force_zip64")) }
        self.f.seek(SeekFrom::Start(item.offset))?;
        self.f.write_all(&local(&item))?;
        self.f.seek(SeekFrom::Start(self.pos))?;
        self.items.push(item);
        Ok(())
    }
    /// ZipFile.close: the central directory, made by Windows (create_system 0) with mode ?rw-------, then the end records.
    pub fn close(mut self) -> io::Result<F> {
        let ended = self.end();
        let start = self.pos;
        for i in std::mem::take(&mut self.items) {
            let mut c = b"PK\x01\x02".to_vec();
            c.extend([20, 0, 20, 0]); c.extend(i.flags.to_le_bytes()); c.extend(8u16.to_le_bytes()); c.extend(i.time.to_le_bytes()); c.extend(i.date.to_le_bytes());
            c.extend(i.crc.to_le_bytes()); c.extend((i.csize as u32).to_le_bytes()); c.extend((i.size as u32).to_le_bytes());
            c.extend((i.name.len() as u16).to_le_bytes()); c.extend([0, 0, 0, 0, 0, 0, 0, 0]); c.extend((0o600u32 << 16).to_le_bytes());
            c.extend((i.offset as u32).to_le_bytes()); c.extend(&i.name);
            self.out(&c)?;
            self.items.push(i);
        }
        let (count, size, pos2) = (self.items.len() as u64, self.pos - start, self.pos);
        if count > 0xFFFF {
            let mut e = b"PK\x06\x06".to_vec();
            e.extend(44u64.to_le_bytes()); e.extend(45u16.to_le_bytes()); e.extend(45u16.to_le_bytes()); e.extend([0; 8]);
            e.extend(count.to_le_bytes()); e.extend(count.to_le_bytes()); e.extend(size.to_le_bytes()); e.extend(start.to_le_bytes());
            e.extend(b"PK\x06\x07"); e.extend(0u32.to_le_bytes()); e.extend(pos2.to_le_bytes()); e.extend(1u32.to_le_bytes());
            self.out(&e)?;
        }
        let mut e = b"PK\x05\x06".to_vec();
        e.extend([0, 0, 0, 0]); e.extend((count.min(0xFFFF) as u16).to_le_bytes()); e.extend((count.min(0xFFFF) as u16).to_le_bytes());
        e.extend((size as u32).to_le_bytes()); e.extend((start as u32).to_le_bytes()); e.extend(0u16.to_le_bytes());
        self.out(&e)?;
        self.f.flush()?;
        ended.map(|_| self.f)
    }
}

// ---- tarfile writer, PAX_FORMAT (Python 3.14): one regular file at a time, as TarFile.add(path, arcname, recursive=False) ----
const BLOCK: usize = 512;
fn octal(n: u64, digits: usize) -> Vec<u8> { let mut v = format!("{:0w$o}", n, w = digits - 1).into_bytes(); v.push(0); v }
fn field(s: &[u8], len: usize) -> Vec<u8> { let mut v = s[..s.len().min(len)].to_vec(); v.resize(len, 0); v }
/// TarInfo._create_header with USTAR_FORMAT: uid and gid 0, no user or group names, as tarfile fills them on Windows.
fn header(name: &[u8], mode: u32, size: u64, mtime: u64, kind: u8) -> Vec<u8> {
    let mut b = Vec::with_capacity(BLOCK);
    b.extend(field(name, 100)); b.extend(octal((mode & 0o7777) as u64, 8)); b.extend(octal(0, 8)); b.extend(octal(0, 8));
    b.extend(octal(size, 12)); b.extend(octal(mtime, 12)); b.extend(b"        "); b.push(kind); b.extend(field(b"", 100));
    b.extend(b"ustar\x0000"); b.extend(field(b"", 32)); b.extend(field(b"", 32)); b.extend(field(b"", 8)); b.extend(field(b"", 8)); b.extend(field(b"", 155));
    b.resize(BLOCK, 0);
    let sum: u32 = b.iter().map(|&x| x as u32).sum();
    b[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
    b
}
/// Python's str() of a float, for the values a file time takes.
pub fn py_float(f: f64) -> String {
    let s = format!("{f}");
    if s.contains(['.', 'e', 'i', 'N']) { s } else { s + ".0" }
}
pub struct TarOut<W: Write> { out: W, offset: u64 }
impl<W: Write> TarOut<W> {
    pub fn new(out: W) -> TarOut<W> { TarOut { out, offset: 0 } }
    fn put(&mut self, b: &[u8]) -> io::Result<()> { self.out.write_all(b)?; self.offset += b.len() as u64; Ok(()) }
    /// Header blocks for a regular file. mtime is os.stat's float st_mtime: the pax header keeps it, the ustar header its rounded value.
    pub fn file_header(&mut self, name: &str, mode: u32, size: u64, mtime: f64) -> io::Result<()> {
        let mut pax: Vec<(&str, String)> = vec![];
        if !name.is_ascii() || name.len() > 100 { pax.push(("path", name.to_string())) }
        if size >= 1 << 33 { pax.push(("size", size.to_string())) }
        let rounded = mtime.round_ties_even();
        let ustar_mtime = if (0.0..8f64.powi(11)).contains(&rounded) { rounded as u64 } else { 0 };
        pax.push(("mtime", py_float(mtime)));
        let mut records = Vec::new();
        for (k, v) in &pax {
            let l = k.len() + v.len() + 3;
            let mut p = 0;
            loop { let n = l + p.to_string().len(); if n == p { break } p = n }
            records.extend(format!("{p} {k}={v}\n").into_bytes());
        }
        let h = header(b"././@PaxHeader", 0, records.len() as u64, 0, b'x');
        self.put(&h)?;
        self.payload(&records)?;
        let ascii: Vec<u8> = name.chars().map(|c| if c.is_ascii() { c as u8 } else { b'?' }).collect();
        let h = header(&ascii, mode, if size >= 1 << 33 { 0 } else { size }, ustar_mtime, b'0');
        self.put(&h)
    }
    fn payload(&mut self, data: &[u8]) -> io::Result<()> { self.put(data)?; self.pad(data.len() as u64) }
    fn pad(&mut self, size: u64) -> io::Result<()> { let r = (size % BLOCK as u64) as usize; if r > 0 { self.put(&vec![0; BLOCK - r])?; } Ok(()) }
    /// TarFile.add for a regular file: the header, exactly size bytes of it, then padding. A shorter file is an error, as copyfileobj makes it.
    pub fn add(&mut self, name: &str, mode: u32, size: u64, mtime: f64, src: &mut dyn Read) -> io::Result<()> {
        self.file_header(name, mode, size, mtime)?;
        let mut left = size;
        let mut b = vec![0u8; 16 * 1024];
        while left > 0 {
            let want = left.min(b.len() as u64) as usize;
            let n = src.read(&mut b[..want])?;
            if n == 0 { return Err(io::Error::other("unexpected end of data")) }
            self.put(&b[..n])?;
            left -= n as u64;
        }
        self.pad(size)
    }
    /// TarFile.close: two zero blocks, then zeros up to a multiple of 20 blocks.
    pub fn finish(mut self) -> io::Result<W> {
        self.put(&[0; 2 * BLOCK])?;
        let r = (self.offset % (20 * BLOCK as u64)) as usize;
        if r > 0 { self.put(&vec![0; 20 * BLOCK - r])? }
        self.out.flush()?;
        Ok(self.out)
    }
}

// ---- tarfile.open(fileobj=stream, mode='r|'): the members of the guest's `tar -cf - .` ----
pub struct Member { pub name: Vec<u8>, pub kind: u8, pub size: u64 }
impl Member {
    /// TarInfo.isfile: REGTYPE, AREGTYPE, CONTTYPE or GNUTYPE_SPARSE.
    pub fn isfile(&self) -> bool { matches!(self.kind, b'0' | 0 | b'7' | b'S') }
}
pub struct TarIn<R: Read> { r: R, offset: u64, left: u64, skip: u64, global: Vec<(Vec<u8>, Vec<u8>)>, global_bytes: u64 }
fn bad(m: &str) -> io::Error { io::Error::new(io::ErrorKind::InvalidData, m.to_string()) }
fn nts(b: &[u8]) -> &[u8] { b.iter().position(|&c| c == 0).map_or(b, |p| &b[..p]) }
/// tarfile.nti: octal digits, or base-256 when the first byte is 0o200 or 0o377.
fn nti(b: &[u8]) -> io::Result<i128> {
    if b[0] == 0o200 || b[0] == 0o377 {
        let mut n: i128 = 0;
        for &c in &b[1..] { n = (n << 8) + c as i128 }
        if b[0] == 0o377 { n -= 1i128 << (8 * (b.len() - 1)) }
        return Ok(n);
    }
    let t = std::str::from_utf8(nts(b)).map_err(|_| bad("invalid header"))?.trim();
    if t.is_empty() { return Ok(0) }
    i128::from_str_radix(t, 8).map_err(|_| bad("invalid header"))
}
fn checksum_ok(b: &[u8]) -> io::Result<bool> {
    let want = nti(&b[148..156])?;
    let (mut u, mut s): (i64, i64) = (256, 256);
    for (i, &c) in b.iter().enumerate() { if (148..156).contains(&i) { continue } u += c as i64; s += c as i8 as i64 }
    Ok(want == u as i128 || want == s as i128)
}
fn blocks(n: u64) -> io::Result<u64> {
    n.div_ceil(BLOCK as u64).checked_mul(BLOCK as u64).ok_or_else(|| bad("invalid header"))
}
/// Pax records, "%d %s=%s\n". Malformed framing is an invalid header.
fn pax_records(buf: &[u8]) -> io::Result<Vec<(Vec<u8>, Vec<u8>)>> {
    let mut out = vec![];
    let mut pos = 0;
    while pos < buf.len() && buf[pos] != 0 {
        let digits = buf[pos..].iter().take_while(|c| c.is_ascii_digit()).count();
        if digits == 0 || buf.get(pos + digits) != Some(&b' ') { return Err(bad("invalid header")) }
        let length: usize = std::str::from_utf8(&buf[pos..pos + digits]).unwrap().parse().map_err(|_| bad("invalid header"))?;
        let end = pos.checked_add(length).filter(|&end| end <= buf.len()).ok_or_else(|| bad("invalid header"))?;
        let start = pos + digits + 1;
        if length < 5 || start >= end - 1 || buf[end - 1] != b'\n' { return Err(bad("invalid header")) }
        let kv = &buf[start..end - 1];
        let Some(eq) = kv.iter().position(|&c| c == b'=') else { return Err(bad("invalid header")) };
        if eq == 0 { return Err(bad("invalid header")) }
        out.push((kv[..eq].to_vec(), kv[eq + 1..].to_vec()));
        pos = end;
    }
    Ok(out)
}
impl<R: Read> TarIn<R> {
    pub fn new(r: R) -> TarIn<R> { TarIn { r, offset: 0, left: 0, skip: 0, global: vec![], global_bytes: 0 } }
    fn fill(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let mut got = 0;
        while got < b.len() { let n = self.r.read(&mut b[got..])?; if n == 0 { break } got += n }
        self.offset += got as u64;
        Ok(got)
    }
    fn data(&mut self, size: u64) -> io::Result<Vec<u8>> {
        let mut b = vec![0u8; blocks(size)? as usize];
        if self.fill(&mut b)? < b.len() { return Err(bad("unexpected end of data")) }
        b.truncate(size as usize);
        Ok(b)
    }
    fn discard(&mut self, mut n: u64) -> io::Result<()> {
        let mut b = [0u8; 8192];
        while n > 0 { let k = self.fill(&mut b[..n.min(8192) as usize])?; if k == 0 { return Err(bad("unexpected end of data")) } n -= k as u64 }
        Ok(())
    }
    /// One header block. Ok(None) is the end: zeros, a short read, or a bad header anywhere but the start, as TarFile.next has it.
    fn block(&mut self, first: bool) -> io::Result<Option<[u8; BLOCK]>> {
        let at = self.offset;
        let mut b = [0u8; BLOCK];
        let n = self.fill(&mut b)?;
        let fail = |m: &str| if at == 0 || !first { Err(bad(m)) } else { Ok(None) };
        if n == 0 { return fail(if at == 0 { "empty file" } else { "empty header" }) }
        if n < BLOCK { return fail("truncated header") }
        if b.iter().all(|&c| c == 0) { return if first { Ok(None) } else { Err(bad("end of file header")) } }
        match checksum_ok(&b) { Ok(true) => Ok(Some(b)), Ok(false) => fail("bad checksum"), Err(_) => fail("invalid header") }
    }
    /// The next member, its data unread. A header after a GNU long name or a pax header must be valid.
    pub fn next(&mut self) -> io::Result<Option<Member>> {
        let rest = self.left.checked_add(self.skip).ok_or_else(|| bad("invalid header"))?;
        self.left = 0; self.skip = 0;
        self.discard(rest)?;
        let mut long: Option<Vec<u8>> = None;
        let mut local: Option<Vec<(Vec<u8>, Vec<u8>)>> = None;
        let mut first = true;
        loop {
            let Some(b) = self.block(first)? else { return Ok(None) };
            first = false;
            let kind = b[156];
            let declared = nti(&b[124..136])?.max(0);
            // These metadata members are read into memory, unlike streamed regular-file data.
            // Bound the untrusted declared size before converting to u64 or rounding to blocks.
            if matches!(kind, b'L' | b'K' | b'x' | b'X' | b'g') && declared > 1024 * 1024 {
                return Err(bad("tar extended header exceeds 1 MiB"));
            }
            let size = u64::try_from(declared).map_err(|_| bad("invalid header"))?;
            match kind {
                b'L' | b'K' => { let d = self.data(size)?; if kind == b'L' { long = Some(nts(&d).to_vec()) } continue }
                b'x' | b'X' | b'g' => {
                    // Global PAX state persists across members; bound aggregate retained metadata.
                    let global_total = if kind == b'g' {
                        Some(self.global_bytes.checked_add(size).filter(|&n| n <= 1024 * 1024)
                            .ok_or_else(|| bad("global PAX metadata exceeds 1 MiB"))?)
                    } else { None };
                    let d = self.data(size)?;
                    let recs = pax_records(&d)?;
                    if let Some(total) = global_total { self.global.extend(recs); self.global_bytes = total }
                    else { local = Some(recs) }
                    continue;
                }
                _ => {}
            }
            let mut name = nts(&b[0..100]).to_vec();
            let prefix = nts(&b[345..500]);
            let mut kind = kind;
            if kind == 0 && name.ends_with(b"/") { kind = b'5' }
            if !prefix.is_empty() && !matches!(kind, b'L' | b'K' | b'S') { name = [prefix, b"/", &name].concat() }
            if let Some(l) = long { name = l }
            let mut size = size;
            for (k, v) in self.global.iter().chain(local.iter().flatten()) {
                match k.as_slice() {
                    b"path" => { let mut v = v.clone(); while v.ends_with(b"/") { v.pop(); } name = v }
                    b"size" => size = std::str::from_utf8(v).ok().and_then(|t| t.parse().ok()).unwrap_or(0),
                    _ => {}
                }
            }
            if kind == b'5' { while name.ends_with(b"/") { name.pop(); } }
            let m = Member { name, kind, size };
            const SUPPORTED: &[u8] = b"0\x0012736455LKS";
            let data = if m.isfile() || !SUPPORTED.contains(&m.kind) { size } else { 0 };
            self.left = data;
            self.skip = blocks(data)? - data;
            return Ok(Some(m));
        }
    }
    /// Read the current member's data. Ends short only at the end of the stream, which is an error.
    pub fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 { return Ok(0) }
        let want = self.left.min(buf.len() as u64) as usize;
        let n = self.r.read(&mut buf[..want])?;
        if n == 0 { return Err(bad("unexpected end of data")) }
        self.offset += n as u64; self.left -= n as u64;
        Ok(n)
    }
    pub fn into_inner(self) -> R { self.r }
}

#[cfg(test)]
mod metadata_limits {
    use super::*;
    #[test]
    fn extended_header_limit_before_payload_read_and_regular_files_stream() {
        const LIMIT: u64=1024*1024;
        for kind in [b'L',b'K',b'x',b'X',b'g'] {
            let h=header(b"metadata",0,LIMIT+1,0,kind);
            let mut r=TarIn::new(std::io::Cursor::new(h));
            let e=r.next().err().expect("oversized metadata must fail");
            assert_eq!(e.kind(),io::ErrorKind::InvalidData);
            assert_eq!(e.to_string(),"tar extended header exceeds 1 MiB", "kind {kind}");
            assert_eq!(r.into_inner().position(),BLOCK as u64,"no payload read");
        }
        // An extended header encoded in base-256 can exceed u64; reject it before narrowing.
        let mut h=header(b"metadata",0,0,0,b'x');
        h[124..136].fill(0);
        h[124]=0o200;h[127]=1; // positive 2^64, beyond u64
        h[148..156].fill(b' ');
        let sum:u32=h.iter().map(|&x| x as u32).sum();
        h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        let mut r=TarIn::new(std::io::Cursor::new(h));
        assert_eq!(r.next().err().unwrap().to_string(),"tar extended header exceeds 1 MiB");
        assert_eq!(r.into_inner().position(),BLOCK as u64);
        // Exactly the limit is accepted; a padding-only PAX payload has no records.
        let mut stream=header(b"metadata",0,LIMIT,0,b'x');
        stream.resize(BLOCK+LIMIT as usize,0);
        stream.extend(header(b"regular",0,0,0,b'0'));
        let mut r=TarIn::new(std::io::Cursor::new(stream));
        assert_eq!(r.next().unwrap().unwrap().name,b"regular");
        // The same length is legal on a regular member. Its data is not allocated by next().
        let h=header(b"regular",0,LIMIT+1,0,b'0');
        let mut r=TarIn::new(std::io::Cursor::new(h));
        let m=r.next().unwrap().unwrap();
        assert_eq!(m.name,b"regular");assert_eq!(m.size,LIMIT+1);
        assert_eq!(r.into_inner().position(),BLOCK as u64);
        // A small valid GNU long name and a regular member still work.
        let mut stream=header(b"metadata",0,5,0,b'L');
        stream.extend(b"name\0");stream.resize(2*BLOCK,0);
        stream.extend(header(b"ignored",0,0,0,b'0'));
        let mut r=TarIn::new(std::io::Cursor::new(stream));
        assert_eq!(r.next().unwrap().unwrap().name,b"name");
    }
}

// ---- zlib.decompressobj(-15): raw INFLATE (RFC 1951), decoded a piece at a time so an entry streams ----
fn zerr(m: &str) -> io::Error { io::Error::new(io::ErrorKind::InvalidData, format!("Error -3 while decompressing data: {m}")) }
/// A canonical Huffman code as a lookup on the next 15 input bits: symbol << 4 | code length, 0 where no code starts.
struct Huff(Vec<u32>);
fn huff(lengths: &[u8]) -> io::Result<Huff> {
    let mut count = [0u32; 16];
    for &l in lengths { count[l as usize] += 1 }
    count[0] = 0;
    let mut left: i64 = 1;
    for c in &count[1..] { left = (left << 1) - *c as i64; if left < 0 { return Err(zerr("invalid code lengths set")) } }
    let mut next = [0u32; 16];
    let mut code = 0u32;
    for l in 1..16 { code = (code + count[l - 1]) << 1; next[l] = code }
    let mut table = vec![0u32; 1 << 15];
    for (sym, &l) in lengths.iter().enumerate() {
        if l == 0 { continue }
        let c = next[l as usize]; next[l as usize] += 1;
        let rev = (0..l).fold(0u32, |r, i| r | ((c >> i) & 1) << (l - 1 - i));
        let mut k = rev as usize;
        while k < 1 << 15 { table[k] = (sym as u32) << 4 | l as u32; k += 1 << l }
    }
    Ok(Huff(table))
}
enum St { Head, Stored(usize), Codes(Box<(Huff, Huff)>), Done }
pub struct Inflate<R: Read> { r: io::BufReader<R>, bits: u64, n: u32, hist: Vec<u8>, given: usize, dropped: u64, st: St, last: bool }
impl<R: Read> Inflate<R> {
    pub fn new(r: R) -> Inflate<R> { Inflate { r: io::BufReader::with_capacity(65536, r), bits: 0, n: 0, hist: vec![], given: 0, dropped: 0, st: St::Head, last: false } }
    /// Whether the end-of-stream marker was reached (decompressobj.eof).
    pub fn eof(&self) -> bool { matches!(self.st, St::Done) }
    fn fill(&mut self) -> io::Result<()> {
        use io::BufRead;
        while self.n <= 56 {
            let buf = self.r.fill_buf()?;
            if buf.is_empty() { break }
            let take = (((64 - self.n) / 8) as usize).min(buf.len());
            for &b in &buf[..take] { self.bits |= (b as u64) << self.n; self.n += 8 }
            self.r.consume(take);
        }
        Ok(())
    }
    fn get(&mut self, k: u32) -> io::Result<u32> {
        if k == 0 { return Ok(0) }
        if self.n < k { self.fill()?; if self.n < k { return Err(zerr("incomplete or truncated stream")) } }
        let v = (self.bits & ((1u64 << k) - 1)) as u32;
        self.bits >>= k; self.n -= k;
        Ok(v)
    }
    fn decode(&mut self, h: &Huff) -> io::Result<u32> {
        if self.n < 15 { self.fill()? }
        let e = h.0[(self.bits & 0x7fff) as usize];
        let l = e & 15;
        if l == 0 { return Err(zerr("invalid code")) }
        if l > self.n { return Err(zerr("incomplete or truncated stream")) }
        self.bits >>= l; self.n -= l;
        Ok(e >> 4)
    }
    fn dynamic(&mut self) -> io::Result<(Huff, Huff)> {
        let (hlit, hdist, hclen) = (self.get(5)? as usize + 257, self.get(5)? as usize + 1, self.get(4)? as usize + 4);
        if hlit > 286 || hdist > 30 { return Err(zerr("too many length or distance symbols")) }
        const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
        let mut cl = [0u8; 19];
        for &o in &ORDER[..hclen] { cl[o] = self.get(3)? as u8 }
        let clh = huff(&cl)?;
        let mut lens: Vec<u8> = Vec::with_capacity(hlit + hdist);
        while lens.len() < hlit + hdist {
            let sym = self.decode(&clh)?;
            let (val, times) = match sym {
                0..=15 => (sym as u8, 1),
                16 => (*lens.last().ok_or_else(|| zerr("invalid bit length repeat"))?, 3 + self.get(2)? as usize),
                17 => (0, 3 + self.get(3)? as usize),
                _ => (0, 11 + self.get(7)? as usize),
            };
            if lens.len() + times > hlit + hdist { return Err(zerr("invalid bit length repeat")) }
            lens.extend(std::iter::repeat_n(val, times));
        }
        if lens[256] == 0 { return Err(zerr("invalid code -- missing end-of-block")) }
        Ok((huff(&lens[..hlit])?, huff(&lens[hlit..])?))
    }
    fn step(&mut self) -> io::Result<()> {
        match std::mem::replace(&mut self.st, St::Done) {
            St::Done => {}
            St::Head => {
                if self.last { return Ok(()) }
                self.last = self.get(1)? == 1;
                self.st = match self.get(2)? {
                    0 => {
                        let drop = self.n % 8; self.get(drop)?;
                        let (len, nlen) = (self.get(16)?, self.get(16)?);
                        if len != !nlen & 0xffff { return Err(zerr("invalid stored block lengths")) }
                        St::Stored(len as usize)
                    }
                    1 => {
                        let mut l = [8u8; 288];
                        l[144..256].fill(9); l[256..280].fill(7);
                        St::Codes(Box::new((huff(&l)?, huff(&[5u8; 32])?)))
                    }
                    2 => St::Codes(Box::new(self.dynamic()?)),
                    _ => return Err(zerr("invalid block type")),
                };
            }
            St::Stored(left) => {
                let mut k = left.min(32768);
                let rest = left - k;
                while k > 0 && self.n >= 8 { let b = self.get(8)? as u8; self.hist.push(b); k -= 1 }
                if k > 0 {
                    let at = self.hist.len();
                    self.hist.resize(at + k, 0);
                    self.r.read_exact(&mut self.hist[at..]).map_err(|_| zerr("incomplete or truncated stream"))?;
                }
                self.st = if rest == 0 { St::Head } else { St::Stored(rest) };
            }
            St::Codes(t) => {
                let start = self.hist.len();
                while self.hist.len() - start < 32768 {
                    let sym = self.decode(&t.0)? as usize;
                    if sym < 256 { self.hist.push(sym as u8); continue }
                    if sym == 256 { self.st = St::Head; return Ok(()) }
                    let i = sym - 257;
                    if i >= 29 { return Err(zerr("invalid literal/length code")) }
                    let len = LBASE[i] as usize + self.get(LEXTRA[i] as u32)? as usize;
                    let d = self.decode(&t.1)? as usize;
                    if d >= 30 { return Err(zerr("invalid distance code")) }
                    let dist = DBASE[d] as usize + self.get(DEXTRA[d] as u32)? as usize;
                    if dist as u64 > self.dropped + self.hist.len() as u64 || dist > self.hist.len() { return Err(zerr("invalid distance too far back")) }
                    let from = self.hist.len() - dist;
                    for j in 0..len { let b = self.hist[from + j]; self.hist.push(b) }
                }
                self.st = St::Codes(t);
            }
        }
        Ok(())
    }
}
impl<R: Read> Read for Inflate<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() { return Ok(0) }
        loop {
            if self.given < self.hist.len() {
                let k = buf.len().min(self.hist.len() - self.given);
                buf[..k].copy_from_slice(&self.hist[self.given..self.given + k]);
                self.given += k;
                return Ok(k);
            }
            if self.eof() && !matches!(self.st, St::Head) { return Ok(0) }
            if self.hist.len() > 65536 {
                let cut = self.hist.len() - 32768;
                self.hist.drain(..cut); self.given -= cut; self.dropped += cut as u64;
            }
            let ended = matches!(self.st, St::Head) && self.last;
            self.step()?;
            if ended { self.st = St::Done; return Ok(0) }
        }
    }
}

// ---- zipfile.ZipFile(path, 'r'): the central directory, then each entry read back with its CRC checked at the end ----
const CP437: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";
fn zbad(m: impl Into<String>) -> io::Error { io::Error::new(io::ErrorKind::InvalidData, m.into()) }
/// ZipInfo filenames: UTF-8 with flag bit 11, else cp437.
fn zip_name(raw: &[u8], flags: u16) -> io::Result<String> {
    if flags & 0x800 != 0 { return String::from_utf8(raw.to_vec()).map_err(|_| zbad("'utf-8' codec can't decode the entry name")) }
    let table: Vec<char> = CP437.chars().collect();
    Ok(raw.iter().map(|&b| if b < 128 { b as char } else { table[b as usize - 128] }).collect())
}
#[derive(Clone, Debug)]
pub struct ZipInfo { pub filename: String, pub orig: String, pub flags: u16, pub method: u16, pub crc: u32, pub csize: u64, pub size: u64, pub offset: u64 }
impl ZipInfo { pub fn is_dir(&self) -> bool { self.filename.ends_with('/') } }
pub struct ZipRead { path: std::path::PathBuf, pub infos: Vec<ZipInfo> }
fn u16le(b: &[u8], at: usize) -> u16 { u16::from_le_bytes([b[at], b[at + 1]]) }
fn u32le(b: &[u8], at: usize) -> u32 { u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) }
fn u64le(b: &[u8], at: usize) -> u64 { u64::from_le_bytes(b[at..at + 8].try_into().unwrap()) }
fn central_bounds(location: u64, size_cd: u64, offset_cd: u64, len: u64) -> io::Result<(u64,u64,usize)> {
    // Bound central-directory storage independently of compressed or streamed file payloads.
    const CENTRAL_LIMIT: u64 = 64 * 1024 * 1024;
    let concat = size_cd.checked_add(offset_cd).and_then(|end| location.checked_sub(end))
        .ok_or_else(|| zbad("Bad offset for central directory"))?;
    let start_cd = offset_cd.checked_add(concat).ok_or_else(|| zbad("Bad offset for central directory"))?;
    if start_cd.checked_add(size_cd) != Some(location) || location > len {
        return Err(zbad("Bad offset for central directory"))
    }
    if size_cd > CENTRAL_LIMIT { return Err(zbad("ZIP central directory exceeds 64 MiB")) }
    let alloc = usize::try_from(size_cd).map_err(|_| zbad("Bad central directory size"))?;
    Ok((concat,start_cd,alloc))
}
impl ZipRead {
    pub fn open(path: &std::path::Path) -> io::Result<ZipRead> {
        let mut f = std::fs::File::open(path)?;
        let len = f.seek(SeekFrom::End(0))?;
        let back = len.min(65536 + 22);
        f.seek(SeekFrom::Start(len - back))?;
        let mut tail = vec![0u8; back as usize];
        f.read_exact(&mut tail)?;
        let Some(at) = (0..tail.len().saturating_sub(21)).rev().find(|&i| &tail[i..i + 4] == b"PK\x05\x06") else { return Err(zbad("File is not a zip file")) };
        let eocd = len - back + at as u64;
        let e = &tail[at..];
        let (mut count, mut size_cd, mut offset_cd) = (u16le(e, 10) as u64, u32le(e, 12) as u64, u32le(e, 16) as u64);
        let mut location = eocd;
        if at >= 20 && &tail[at - 20..at - 16] == b"PK\x06\x07" {
            let z64 = u64le(&tail, at - 20 + 8);
            let mut r = [0u8; 56];
            if z64.checked_add(r.len() as u64).is_none_or(|end| end > eocd - 20) {
                return Err(zbad("Corrupt zip64 end of central directory record"))
            }
            f.seek(SeekFrom::Start(z64))?;
            f.read_exact(&mut r)?;
            if &r[..4] != b"PK\x06\x06" { return Err(zbad("Corrupt zip64 end of central directory record")) }
            count = u64le(&r, 32); size_cd = u64le(&r, 40); offset_cd = u64le(&r, 48);
            location = z64;
        }
        // Data in front of the archive moves every offset by the same amount.
        let (concat, start_cd, alloc) = central_bounds(location, size_cd, offset_cd, len)?;
        f.seek(SeekFrom::Start(start_cd))?;
        let mut cd = Vec::new();
        cd.try_reserve_exact(alloc).map_err(|_| zbad("Bad central directory size"))?;
        cd.resize(alloc, 0);
        f.read_exact(&mut cd)?;
        let (mut infos, mut p) = (vec![], 0usize);
        while p + 46 <= cd.len() {
            if &cd[p..p + 4] != b"PK\x01\x02" { return Err(zbad("Bad magic number for central directory")) }
            let (flags, method, crc) = (u16le(&cd, p + 8), u16le(&cd, p + 10), u32le(&cd, p + 16));
            let (mut csize, mut size) = (u32le(&cd, p + 20) as u64, u32le(&cd, p + 24) as u64);
            let (nl, xl, cl) = (u16le(&cd, p + 28) as usize, u16le(&cd, p + 30) as usize, u16le(&cd, p + 32) as usize);
            let mut offset = u32le(&cd, p + 42) as u64;
            if p + 46 + nl + xl + cl > cd.len() { return Err(zbad("Truncated central directory")) }
            let orig = zip_name(&cd[p + 46..p + 46 + nl], flags)?;
            let extra = &cd[p + 46 + nl..p + 46 + nl + xl];
            let mut x = 0;
            while x + 4 <= extra.len() {
                let (id, n) = (u16le(extra, x), u16le(extra, x + 2) as usize);
                if x + 4 + n > extra.len() { break }
                if id == 1 {
                    let mut q = x + 4;
                    for v in [&mut size, &mut csize, &mut offset] {
                        if *v == 0xFFFF_FFFF { if q + 8 > x + 4 + n { return Err(zbad("Corrupt extra field 0001")) } *v = u64le(extra, q); q += 8 }
                    }
                }
                x += 4 + n;
            }
            let mut filename = orig.split('\0').next().unwrap_or("").to_string();
            if cfg!(windows) { filename = filename.replace('\\', "/") }
            let offset = offset.checked_add(concat).filter(|&n| n.checked_add(30).is_some_and(|end| end <= start_cd))
                .ok_or_else(|| zbad("Bad offset for file header"))?;
            infos.push(ZipInfo { filename, orig, flags, method, crc, csize, size, offset });
            p += 46 + nl + xl + cl;
        }
        if (infos.len() as u64) < count.min(0xFFFF) && count != 0xFFFF { return Err(zbad("Truncated central directory")) }
        Ok(ZipRead { path: path.to_path_buf(), infos })
    }
    pub fn names(&self) -> Vec<String> { self.infos.iter().map(|i| i.filename.clone()).collect() }
    /// ZipFile.getinfo: the last entry with this name.
    pub fn info(&self, name: &str) -> io::Result<&ZipInfo> {
        self.infos.iter().rev().find(|i| i.filename == name).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("There is no item named {} in the archive", crate::py_repr(name))))
    }
    pub fn open_entry(&self, info: &ZipInfo) -> io::Result<EntryReader> {
        let mut f = std::fs::File::open(&self.path)?;
        f.seek(SeekFrom::Start(info.offset))?;
        let mut h = [0u8; 30];
        f.read_exact(&mut h).map_err(|_| zbad("Truncated file header"))?;
        if &h[..4] != b"PK\x03\x04" { return Err(zbad("Bad magic number for file header")) }
        let (nl, xl) = (u16le(&h, 26) as usize, u16le(&h, 28) as usize);
        let mut raw = vec![0u8; nl];
        f.read_exact(&mut raw)?;
        let fname = zip_name(&raw, u16le(&h, 6))?;
        if fname != info.orig { return Err(zbad(format!("File name in directory {} and header {} differ.", crate::py_repr(&info.orig), crate::py_repr(&fname)))) }
        f.seek(SeekFrom::Current(xl as i64))?;
        if info.flags & 1 != 0 { return Err(io::Error::other(format!("File {} is encrypted, password required for extraction", crate::py_repr(&info.filename)))) }
        let body = f.take(info.csize);
        let inner: Box<dyn Read> = match info.method {
            0 => Box::new(io::BufReader::new(body)),
            8 => Box::new(Inflate::new(body)),
            _ => return Err(io::Error::new(io::ErrorKind::Unsupported, "That compression method is not supported")),
        };
        Ok(EntryReader { inner, left: info.size, crc: 0, want: info.crc, name: info.filename.clone() })
    }
    /// ZipFile.read(name)
    pub fn read(&self, name: &str) -> io::Result<Vec<u8>> {
        let mut r = self.open_entry(self.info(name)?)?;
        let mut out = vec![];
        r.read_to_end(&mut out)?;
        Ok(out)
    }
}
pub struct EntryReader { inner: Box<dyn Read>, left: u64, crc: u32, want: u32, name: String }
impl Read for EntryReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() { return Ok(0) }
        let k = (buf.len() as u64).min(self.left) as usize;
        let n = if k == 0 { 0 } else { self.inner.read(&mut buf[..k])? };
        self.crc = crc32(self.crc, &buf[..n]);
        self.left -= n as u64;
        if (n == 0 || self.left == 0) && self.crc != self.want { self.want = self.crc; return Err(zbad(format!("Bad CRC-32 for file {}", crate::py_repr(&self.name)))) }
        Ok(n)
    }
}


#[cfg(test)]
mod reviewed_archive_bounds {
    use super::*;
    #[test]
    fn pax_record_checked_lengths() {
        assert_eq!(pax_records(b"9 path=x\n").unwrap(),vec![(b"path".to_vec(),b"x".to_vec())]);
        let over = format!("9 path=x\n{} x=y\n",usize::MAX);
        assert_eq!(pax_records(over.as_bytes()).unwrap_err().kind(),io::ErrorKind::InvalidData);
        assert!(pax_records(b"5 0000\n").is_err());
        assert!(blocks(u64::MAX).is_err());
        assert_eq!(blocks(513).unwrap(),1024);
    }
    #[test]
    fn persistent_global_metadata_budget_before_read() {
        let limit=1024*1024u64;
        let mut stream=header(b"global",0,limit,0,b'g');
        // Valid global path followed by permitted zero padding.
        stream.extend(b"9 path=x\n");
        stream.resize(BLOCK+limit as usize,0);
        stream.extend(header(b"regular",0,0,0,b'0'));
        stream.extend(header(b"global",0,1,0,b'g')); // no payload read
        let mut r=TarIn::new(std::io::Cursor::new(stream));
        assert_eq!(r.next().unwrap().unwrap().name,b"x");
        assert_eq!(r.next().err().unwrap().to_string(),"global PAX metadata exceeds 1 MiB");
        assert_eq!(r.into_inner().position(),limit+3*BLOCK as u64);
        // Small independent global records remain usable across members, latest wins.
        let mut stream=vec![];
        for record in [b"9 path=x\n",b"9 path=y\n"] {
            stream.extend(header(b"global",0,record.len() as u64,0,b'g'));
            stream.extend(record);stream.resize(stream.len().div_ceil(BLOCK)*BLOCK,0);
        }
        stream.extend(header(b"regular",0,0,0,b'0'));
        assert_eq!(TarIn::new(std::io::Cursor::new(stream)).next().unwrap().unwrap().name,b"y");
    }
    #[test]
    fn zip_directory_bounds_are_checked_without_allocating() {
        assert_eq!(central_bounds(100,40,50,120).unwrap(),(10,60,40));
        assert!(central_bounds(100,u64::MAX,2,120).is_err());
        assert!(central_bounds(100,40,70,120).is_err());
        assert!(central_bounds(100,40,50,99).is_err());
        let max=64*1024*1024;
        assert_eq!(central_bounds(max, max,0,max).unwrap(),(0,0,max as usize));
        assert_eq!(central_bounds(max+1,max+1,0,max+1).unwrap_err().to_string(),"ZIP central directory exceeds 64 MiB");
    }
}
