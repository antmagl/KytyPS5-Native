#![allow(clippy::missing_safety_doc)]
use oozextract::Extractor;
use std::cell::RefCell;
use std::sync::OnceLock;

/// `PKG_KRAKEN_FAST=1` (or true/on/yes) selects the optimized Kraken decoder paths.
/// Unset or false/0 keeps the reference decoder. The value is read once per process.
fn parse_fast_flag(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "on" | "yes"
    )
}

fn fast_decoder_enabled() -> bool {
    static FAST: OnceLock<bool> = OnceLock::new();
    *FAST.get_or_init(|| {
        std::env::var("PKG_KRAKEN_FAST")
            .map(|value| parse_fast_flag(&value))
            .unwrap_or(false)
    })
}

/// Reused per thread: the Kraken decoder's scratch buffers are 3 x 256 KiB and were zeroed and
/// allocated on every span before. The Oodle frame is also assembled in one reused vector.
struct Scratch {
    stream: Vec<u8>,
    extractor: Extractor,
}

impl Scratch {
    fn new() -> Self {
        Self {
            stream: Vec::with_capacity(0x40000 + 16),
            extractor: Extractor::new(),
        }
    }
}

thread_local! {
    static SCRATCH: RefCell<Scratch> = RefCell::new(Scratch::new());
}

/// Decode only the second 128 KiB chunk of a two-chunk span, using the first chunk already in
/// `out[..0x20000]` as history. `flags` uses the same nibble convention as
/// `kyty_kraken_decode_pfs_block`.
#[no_mangle]
pub unsafe extern "C" fn kyty_kraken_decode_pfs_chunk1(
    payload: *const u8,
    payload_len: usize,
    uncompressed_len: usize,
    flags: i32,
    out: *mut u8,
    out_cap: usize,
    stop_out: usize,
) -> i32 {
    const CHUNK_MAX: usize = 0x20000;
    if payload.is_null() || out.is_null() || payload_len == 0 ||
        uncompressed_len <= CHUNK_MAX || uncompressed_len > out_cap ||
        uncompressed_len > 2 * CHUNK_MAX {
        return -1;
    }
    let payload = std::slice::from_raw_parts(payload, payload_len);
    let out = std::slice::from_raw_parts_mut(out, uncompressed_len);
    SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        match decode_chunk1(&mut scratch, payload, out, flags, stop_out, fast_decoder_enabled()) {
            Ok(()) => 0,
            Err(code) => -code,
        }
    })
}

fn decode_chunk1(
    scratch: &mut Scratch,
    payload: &[u8],
    out: &mut [u8],
    flags: i32,
    stop_out: usize,
    fast: bool,
) -> Result<(), i32> {
    const CHUNK_MAX: usize = 0x20000;
    let d1 = out.len() - CHUNK_MAX;
    let lz1 = (flags & 0x20) != 0;
    let sub1 = (flags & 0x10) != 0;
    let stream = &mut scratch.stream;
    stream.clear();
    stream.extend_from_slice(&[0x8C, 0x06, 0, 0, 0]);
    append_chunk(stream, payload, d1, lz1, sub1)?;
    let body_len = stream.len() - 5;
    if body_len == 0 || body_len >= 0x3FFFF {
        return Err(12);
    }
    let q = (body_len - 1) as u32;
    stream[2] = ((q >> 16) & 0xFF) as u8;
    stream[3] = ((q >> 8) & 0xFF) as u8;
    stream[4] = (q & 0xFF) as u8;
    let valid = if stop_out == 0 {
        out.len()
    } else {
        stop_out.clamp(CHUNK_MAX, out.len())
    };
    scratch.extractor.set_fast_decoder(fast);
    match scratch
        .extractor
        .read_chunk_with_history_limited(stream, out, CHUNK_MAX, d1, valid)
    {
        Ok(n) if n == d1 => Ok(()),
        Ok(_) => Err(20),
        Err(_) => Err(21),
    }
}

/// Decode one headerless PFS/NAPS Kraken block.
/// flags follow the PFS boundary nibble convention kept by NAPS:
///   bit0 literal sub/delta for chunk0, bit1 LZ chunk0,
///   bit4 literal sub/delta for chunk1, bit5 LZ chunk1.
/// Returns 0 on success, negative on malformed/unsupported input.
#[no_mangle]
pub unsafe extern "C" fn kyty_kraken_decode_pfs_block(
    payload: *const u8,
    payload_len: usize,
    uncompressed_len: usize,
    flags: i32,
    first_chunk_comp: usize,
    out: *mut u8,
    out_cap: usize,
) -> i32 {
    kyty_kraken_decode_pfs_block_limited(
        payload,
        payload_len,
        uncompressed_len,
        flags,
        first_chunk_comp,
        out,
        out_cap,
        0,
    )
}

/// Like `kyty_kraken_decode_pfs_block`, but only the first `stop_out` output bytes
/// need to be valid (`0` means the whole block). Returns the same codes.
#[no_mangle]
pub unsafe extern "C" fn kyty_kraken_decode_pfs_block_limited(
    payload: *const u8,
    payload_len: usize,
    uncompressed_len: usize,
    flags: i32,
    first_chunk_comp: usize,
    out: *mut u8,
    out_cap: usize,
    stop_out: usize,
) -> i32 {
    if payload.is_null() || out.is_null() || uncompressed_len == 0 || uncompressed_len > out_cap || uncompressed_len > 0x40000 {
        return -1;
    }
    let payload = std::slice::from_raw_parts(payload, payload_len);
    let out = std::slice::from_raw_parts_mut(out, uncompressed_len);
    SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        match decode_block(
            &mut scratch,
            payload,
            out,
            flags,
            first_chunk_comp,
            stop_out,
            fast_decoder_enabled(),
        ) {
            Ok(()) => 0,
            Err(code) => -code,
        }
    })
}

fn decode_block(
    scratch: &mut Scratch,
    payload: &[u8],
    out: &mut [u8],
    flags: i32,
    first_chunk_comp: usize,
    stop_out: usize,
    fast: bool,
) -> Result<(), i32> {
    const CHUNK_MAX: usize = 0x20000;
    let u = out.len();
    let d0 = u.min(CHUNK_MAX);
    let d1 = u - d0;
    let c0 = if d1 == 0 { payload.len() } else { first_chunk_comp };
    if c0 == 0 || c0 > payload.len() || (d1 == 0 && c0 != payload.len()) {
        return Err(10);
    }
    let c1 = payload.len() - c0;
    if d1 == 0 && c1 != 0 {
        return Err(11);
    }

    let lz0 = (flags & 0x02) != 0;
    let sub0 = (flags & 0x01) != 0;
    let lz1 = (flags & 0x20) != 0;
    let sub1 = (flags & 0x10) != 0;

    // Rebuild an Oodle LZ block frame directly in the reused vector:
    // 2-byte block header + 3-byte quantum header + chunk stream.
    let stream = &mut scratch.stream;
    stream.clear();
    stream.extend_from_slice(&[0x8C, 0x06, 0, 0, 0]);
    append_chunk(stream, &payload[..c0], d0, lz0, sub0)?;
    if d1 > 0 {
        append_chunk(stream, &payload[c0..], d1, lz1, sub1)?;
    }
    let body_len = stream.len() - 5;
    if body_len == 0 || body_len >= 0x3FFFF {
        return Err(12);
    }
    let q = (body_len - 1) as u32;
    stream[2] = ((q >> 16) & 0xFF) as u8;
    stream[3] = ((q >> 8) & 0xFF) as u8;
    stream[4] = (q & 0xFF) as u8;

    let valid = if stop_out == 0 {
        u
    } else {
        stop_out.clamp(1, u)
    };
    scratch.extractor.set_fast_decoder(fast);
    match scratch.extractor.read_from_slice_limited(stream, out, valid) {
        Ok(n) if n == u => Ok(()),
        Ok(n) => { if std::env::var("KYTY_KRAKEN_DEBUG").is_ok() { eprintln!("kraken short n={} u={}", n, u); } Err(20) },
        Err(e) => { if std::env::var("KYTY_KRAKEN_DEBUG").is_ok() { eprintln!("kraken err {:?}", e); } Err(21) },
    }
}

fn append_chunk(body: &mut Vec<u8>, src: &[u8], dst_len: usize, lz: bool, sub_literals: bool) -> Result<(), i32> {
    if src.len() == dst_len {
        // verbatim copy form: newLZ header with mode=0 and src_used == dst_count
        let hdr = 0x800000u32 | (src.len() as u32 & 0x7FFFF);
        body.extend_from_slice(&hdr.to_be_bytes()[1..]);
        body.extend_from_slice(src);
        return Ok(());
    }
    if src.len() > 0x7FFFF {
        return Err(13);
    }
    if lz {
        let mode: u32 = if sub_literals { 0 } else { 1 };
        let hdr = 0x800000u32 | (mode << 19) | (src.len() as u32 & 0x7FFFF);
        body.extend_from_slice(&hdr.to_be_bytes()[1..]);
        body.extend_from_slice(src);
    } else {
        // bare entropy array: its own header starts the chunk; decoder checks bit 23 clear
        if src.is_empty() || (src[0] & 0x80) != 0 {
            return Err(14);
        }
        body.extend_from_slice(src);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_stream(bytes: &[u8]) -> Vec<u8> {
        assert!(bytes.len() <= 0x3FFFF);
        // 3-byte memcopy form; the first byte stays below 0x80 so the offset
        // section in front of this stream is not mistaken for the multi-table mode.
        let mut out = Vec::with_capacity(3 + bytes.len());
        out.push(0);
        out.push((bytes.len() >> 8) as u8);
        out.push(bytes.len() as u8);
        out.extend_from_slice(bytes);
        out
    }

    /// Pack 1-bit symbols LSB-first into bytes.
    fn pack_lsb_bits(symbols: impl Iterator<Item = bool>) -> Vec<u8> {
        let mut out = Vec::new();
        let mut byte = 0u8;
        let mut bit = 0;
        for one in symbols {
            if one {
                byte |= 1 << bit;
            }
            bit += 1;
            if bit == 8 {
                out.push(byte);
                byte = 0;
                bit = 0;
            }
        }
        if bit != 0 {
            out.push(byte);
        }
        out
    }

    /// Encode `data` as a Huffman-compressed byte stream (chunk type 2, old sparse
    /// two-symbol code, both symbols one bit long).
    fn huffman_stream(data: &[u8]) -> Vec<u8> {
        assert!(data.len() > 0);
        let sym0 = data[0];
        let sym1 = data
            .iter()
            .copied()
            .find(|&b| b != sym0)
            .expect("need two distinct symbols");

        // Code-length header, MSB-first: old format, sparse, 2 symbols, length bits 0 (len 1).
        let mut header_bits = Vec::new();
        let mut put_bits = |value: u32, count: usize| {
            for i in (0..count).rev() {
                header_bits.push(((value >> i) & 1) != 0);
            }
        };
        put_bits(0, 2);
        put_bits(2, 8);
        put_bits(0, 3);
        put_bits(u32::from(sym0), 8);
        put_bits(u32::from(sym1), 8);
        assert_eq!(header_bits.len(), 29);
        let mut header = Vec::new();
        for chunk in header_bits.chunks(8) {
            let mut b = 0u8;
            for (i, bit) in chunk.iter().enumerate() {
                if *bit {
                    b |= 1 << (7 - i);
                }
            }
            header.push(b);
        }
        // The 29-bit header is padded to 32 bits by the last chunk's unused zero bits.
        assert_eq!(header.len(), 4);

        let bits: Vec<bool> = data.iter().map(|&b| b == sym1).collect();
        let f_bits: Vec<bool> = bits.iter().copied().step_by(3).collect();
        let b_bits: Vec<bool> = bits.iter().copied().skip(1).step_by(3).collect();
        let m_bits: Vec<bool> = bits.iter().copied().skip(2).step_by(3).collect();
        let front = pack_lsb_bits(f_bits.into_iter());
        let mid = pack_lsb_bits(m_bits.into_iter());
        let mut back = pack_lsb_bits(b_bits.into_iter());
        back.reverse();

        let split_mid = front.len();
        assert_u16(split_mid);
        let mut type12 = Vec::new();
        type12.extend(header);
        type12.extend((split_mid as u16).to_le_bytes());
        type12.extend(&front);
        type12.extend(&mid);
        type12.extend(&back);

        let src_size = type12.len();
        let dst_size = data.len();
        assert!(src_size <= 0x3FF && dst_size > src_size && dst_size - src_size - 1 <= 0x3FF);
        let delta = dst_size - src_size - 1;
        let chunk_type = 2usize;
        let b0 = 0x80u8 | ((chunk_type as u8 & 7) << 4) | ((delta >> 6) as u8 & 0xF);
        let b1 = ((delta as u8 & 0x3F) << 2) | ((src_size >> 8) as u8 & 3);
        let b2 = src_size as u8;
        let mut out = vec![b0, b1, b2];
        out.extend(type12);
        out
    }

    fn assert_u16(v: usize) {
        assert!(v <= u16::MAX as usize);
    }

    /// A valid Kraken LZ stream whose command stream uses the Huffman decoder.
    fn huffman_lz_payload(num_commands: usize) -> (Vec<u8>, Vec<u8>) {
        let initial = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let commands: Vec<u8> = (0..num_commands)
            .map(|i| if i % 2 == 0 { 0x38 } else { 0x34 })
            .collect();
        let mut payload = initial.to_vec();
        payload.push(0x80);
        payload.extend(raw_stream(&[])); // literals
        payload.extend(huffman_stream(&commands));
        payload.extend(raw_stream(&[])); // offsets
        payload.extend(raw_stream(&[])); // extended lengths
        let mut expected = initial.to_vec();
        for command in &commands {
            let match_len = 2 + ((command >> 2) & 0xF) as usize;
            for _ in 0..match_len {
                // offset=0 selects the initial -8 recent offset.
                let n = expected.len();
                expected.push(expected[n - 8]);
            }
        }
        (payload, expected)
    }

    /// Build a full Oodle stream (headers included) for a PFS block payload.
    fn wrap_block(payload: &[u8], dst_len: usize, flags: i32, first_chunk_comp: usize) -> Vec<u8> {
        // Build through the same framing path the wrapper uses.
        let mut stream = vec![0x8C, 0x06, 0, 0, 0];
        let d0 = dst_len.min(0x20000);
        let d1 = dst_len - d0;
        let c0 = if d1 == 0 { payload.len() } else { first_chunk_comp };
        append_chunk(
            &mut stream,
            &payload[..c0],
            d0,
            (flags & 0x02) != 0,
            (flags & 0x01) != 0,
        )
        .unwrap();
        if d1 > 0 {
            append_chunk(
                &mut stream,
                &payload[c0..],
                d1,
                (flags & 0x20) != 0,
                (flags & 0x10) != 0,
            )
            .unwrap();
        }
        let body_len = stream.len() - 5;
        let q = (body_len - 1) as u32;
        stream[2] = ((q >> 16) & 0xFF) as u8;
        stream[3] = ((q >> 8) & 0xFF) as u8;
        stream[4] = (q & 0xFF) as u8;
        stream
    }

    /// A valid two-chunk (256 KiB) span payload.
    fn two_chunk_payload() -> (Vec<u8>, Vec<u8>, usize) {
        let initial = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let final_literals = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let mut chunk0 = initial.to_vec();
        chunk0.push(0x80);
        chunk0.extend(raw_stream(&final_literals));
        let commands0 = vec![0x38u8; (0x20000 - 8 - final_literals.len()) / 16];
        chunk0.extend(raw_stream(&commands0));
        chunk0.extend(raw_stream(&[]));
        chunk0.extend(raw_stream(&[]));
        let first_chunk_comp = chunk0.len();

        let mut chunk1 = vec![0x80];
        chunk1.extend(raw_stream(&[]));
        let commands1 = vec![0x38u8; 0x20000 / 16];
        chunk1.extend(raw_stream(&commands1));
        chunk1.extend(raw_stream(&[]));
        chunk1.extend(raw_stream(&[]));

        let mut payload = chunk0;
        payload.extend(chunk1);
        let mut expected = initial.to_vec();
        while expected.len() < 0x20000 - final_literals.len() {
            let n = expected.len();
            expected.push(expected[n - 8]);
        }
        expected.extend_from_slice(&final_literals);
        while expected.len() < 0x40000 {
            let n = expected.len();
            expected.push(expected[n - 8]);
        }
        (payload, expected, first_chunk_comp)
    }

    /// A valid Kraken LZ stream whose offsets use explicit offset-stream entries.
    fn offset_lz_payload(entries: usize) -> (Vec<u8>, Vec<u8>) {
        let initial = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let mut payload = initial.to_vec();
        payload.push(0x80);
        payload.extend(raw_stream(&[])); // literals
        let commands: Vec<u8> = vec![0xF8; entries]; // offs_index=3, matchlen=16, litlen=0
        payload.extend(raw_stream(&commands));
        payload.extend(raw_stream(&vec![0u8; entries])); // offset parameter bytes
        payload.extend(raw_stream(&[])); // extended lengths
        payload.extend_from_slice(&[0u8; 16]); // forward/backward offset bits
        let mut expected = initial.to_vec();
        for _ in 0..entries * 16 {
            let n = expected.len();
            expected.push(expected[n - 8]);
        }
        (payload, expected)
    }

    /// A small valid NAPS/PFS Kraken LZ stream (mode 1, no offsets or extended lengths).
    fn simple_lz_payload() -> (Vec<u8>, Vec<u8>) {
        let initial = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let mut payload = initial.to_vec();
        payload.push(0x80); // excess-framed, no excess bytes
        payload.extend(raw_stream(&[])); // literals
        let commands = [56u8; 10]; // offs_index=0, matchlen=16, litlen=0
        payload.extend(raw_stream(&commands));
        payload.extend(raw_stream(&[])); // offsets
        payload.extend(raw_stream(&[])); // extended lengths
        let mut expected = initial.to_vec();
        while expected.len() < 8 + commands.len() * 16 {
            let n = expected.len();
            expected.push(expected[n - 8]);
        }
        (payload, expected)
    }

    /// A valid mode-0 (literal delta) LZ stream with both literals and a match.
    fn mode0_lz_payload() -> (Vec<u8>, Vec<u8>) {
        let initial = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let literals = [10u8, 20];
        let command = (14usize << 2) | 2; // offs_index=0, matchlen=16, litlen=2
        let mut payload = initial.to_vec();
        payload.push(0x80);
        payload.extend(raw_stream(&literals));
        payload.extend(raw_stream(&[command as u8]));
        payload.extend(raw_stream(&[]));
        payload.extend(raw_stream(&[]));
        let mut expected = initial.to_vec();
        expected.push(expected[0].wrapping_add(literals[0]));
        expected.push(expected[1].wrapping_add(literals[1]));
        for _ in 0..16 {
            let n = expected.len();
            expected.push(expected[n - 8]);
        }
        (payload, expected)
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Outcome {
        Ok(Vec<u8>),
        Err(i32),
        Panic,
    }

    fn run_case(payload: &[u8], flags: i32, out_len: usize, fast: bool) -> Outcome {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut out = vec![0xA5u8; out_len];
            let mut scratch = Scratch::new();
            decode_block(&mut scratch, payload, &mut out, flags, 0, 0, fast).map(|_| out)
        }));
        match result {
            Ok(Ok(bytes)) => Outcome::Ok(bytes),
            Ok(Err(code)) => Outcome::Err(code),
            Err(_) => Outcome::Panic,
        }
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    #[test]
    fn large_huffman_lz_decodes_old_and_new_identically() {
        let (payload, expected) = huffman_lz_payload(901);
        let new = run_case(&payload, 0x02, expected.len(), true);
        let old = run_case(&payload, 0x02, expected.len(), false);
        assert_eq!(new, Outcome::Ok(expected));
        assert_eq!(old, new);
    }

    #[test]
    fn limited_output_and_chunk1_match_the_full_decode() {
        let (payload, expected) = simple_lz_payload();
        let mut full = vec![0xA5u8; expected.len()];
        let mut full_scratch = Scratch::new();
        assert_eq!(
            decode_block(&mut full_scratch, &payload, &mut full, 0x02, 0, 0, true),
            Ok(())
        );
        assert_eq!(full, expected);

        let stop = 32usize;
        let mut partial = vec![0xA5u8; expected.len()];
        let mut partial_scratch = Scratch::new();
        assert_eq!(
            decode_block(&mut partial_scratch, &payload, &mut partial, 0x02, 0, stop, true),
            Ok(())
        );
        assert_eq!(&partial[..stop], &full[..stop]);

        let (two_chunk, two_expected, first_chunk_comp) = two_chunk_payload();
        let mut decoded = vec![0u8; two_expected.len()];
        let mut scratch = Scratch::new();
        assert_eq!(
            decode_block(
                &mut scratch,
                &two_chunk,
                &mut decoded,
                0x22,
                first_chunk_comp,
                0,
                true
            ),
            Ok(())
        );
        assert_eq!(decoded, two_expected);

        for fast in [false, true] {
            let mut chunk1_out = two_expected.clone();
            chunk1_out[0x20000..].fill(0x5A);
            let mut scratch1 = Scratch::new();
            assert_eq!(
                decode_chunk1(
                    &mut scratch1,
                    &two_chunk[first_chunk_comp..],
                    &mut chunk1_out,
                    0x22,
                    0,
                    fast
                ),
                Ok(())
            );
            assert_eq!(chunk1_out, two_expected);
        }
        let mut chunk1_out = two_expected.clone();
        chunk1_out[0x20000..].fill(0x5A);
        let rc = unsafe {
            kyty_kraken_decode_pfs_chunk1(
                two_chunk[first_chunk_comp..].as_ptr(),
                two_chunk.len() - first_chunk_comp,
                0x40000,
                0x22,
                chunk1_out.as_mut_ptr(),
                chunk1_out.len(),
                0,
            )
        };
        assert_eq!(rc, 0);
        assert_eq!(chunk1_out, two_expected);
    }

    #[test]
    fn pkg_kraken_fast_switch_parsing() {
        for value in ["1", "true", "TRUE", "on", "Yes", " 1 "] {
            assert!(parse_fast_flag(value), "{value:?}");
        }
        for value in ["", "0", "false", "off", "no", "garbage"] {
            assert!(!parse_fast_flag(value), "{value:?}");
        }
    }

    #[test]
    fn c_abi_block_entry_points_decode() {
        let (payload, expected) = simple_lz_payload();
        let mut out = vec![0xA5u8; expected.len()];
        let rc = unsafe {
            kyty_kraken_decode_pfs_block(
                payload.as_ptr(),
                payload.len(),
                expected.len(),
                0x02,
                0,
                out.as_mut_ptr(),
                out.len(),
            )
        };
        assert_eq!(rc, 0);
        assert_eq!(out, expected);

        let mut limited = vec![0xA5u8; expected.len()];
        let stop = 48usize;
        let rc = unsafe {
            kyty_kraken_decode_pfs_block_limited(
                payload.as_ptr(),
                payload.len(),
                expected.len(),
                0x02,
                0,
                limited.as_mut_ptr(),
                limited.len(),
                stop,
            )
        };
        assert_eq!(rc, 0);
        assert_eq!(&limited[..stop], &expected[..stop]);
    }

    #[test]
    fn extractor_reuse_keeps_the_full_output_length() {
        let (payload, expected) = simple_lz_payload();
        let stream = wrap_block(&payload, expected.len(), 0x02, 0);
        let mut extractor = Extractor::new();
        let mut first = vec![0u8; expected.len()];
        assert_eq!(
            extractor.read_from_slice(&stream, &mut first).ok(),
            Some(expected.len())
        );
        assert_eq!(first, expected);
        let mut second = vec![0u8; expected.len()];
        assert_eq!(
            extractor.read_from_slice(&stream, &mut second).ok(),
            Some(expected.len())
        );
        assert_eq!(second, expected);
    }

    #[test]
    fn mode0_lz_decodes_old_and_new_identically() {
        let (payload, expected) = mode0_lz_payload();
        for flags in [0x03, 0x02] {
            let new = run_case(&payload, flags, expected.len(), true);
            let old = run_case(&payload, flags, expected.len(), false);
            if flags == 0x03 {
                assert_eq!(new, Outcome::Ok(expected.clone()));
            }
            assert_eq!(old, new, "flags {flags:#x}");
        }
    }

    #[test]
    fn old_and_new_kraken_decoders_agree_on_random_and_broken_inputs() {
        let (simple, simple_expected) = simple_lz_payload();
        let (huffman, huffman_expected) = huffman_lz_payload(91);
        let (large_huffman, large_huffman_expected) = huffman_lz_payload(901);
        let (offsets, offsets_expected) = offset_lz_payload(16);
        let (mode0, mode0_expected) = mode0_lz_payload();
        let bases: [(&[u8], usize, i32); 5] = [
            (&simple, simple_expected.len(), 0x02),
            (&huffman, huffman_expected.len(), 0x02),
            (&large_huffman, large_huffman_expected.len(), 0x02),
            (&offsets, offsets_expected.len(), 0x02),
            (&mode0, mode0_expected.len(), 0x03),
        ];
        let mut rng = Rng(0x9e3779b97f4a7c15);
        for case in 0..8192usize {
            let (payload, flags, out_len) = match case % 3 {
                0 => {
                    // Purely random bytes.
                    let len = rng.below(300);
                    let mut payload: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
                    if len > 4 {
                        payload[0] &= 0x7F;
                    }
                    let flags = match rng.below(8) {
                        0 => 0,
                        1 => 1,
                        2 => 2,
                        3 => 3,
                        4 => 0x10,
                        5 => 0x20,
                        6 => 0x30,
                        _ => 0x22,
                    };
                    let out_len = 1 + rng.below(512);
                    (payload, flags, out_len)
                }
                1 => {
                    // Mutated valid streams: bit flips, byte replacements, truncation and extensions.
                    let (base, expected_len, base_flags) = bases[rng.below(bases.len())];
                    let mut payload = base.to_vec();
                    let mutations = 1 + rng.below(6);
                    for _ in 0..mutations {
                        if payload.is_empty() {
                            payload.push(rng.next() as u8);
                            continue;
                        }
                        match rng.below(4) {
                            0 => {
                                let i = rng.below(payload.len());
                                payload[i] ^= 1 << rng.below(8);
                            }
                            1 => {
                                let i = rng.below(payload.len());
                                payload[i] = rng.next() as u8;
                            }
                            2 => {
                                let new_len = rng.below(payload.len() + 1);
                                payload.truncate(new_len);
                            }
                            _ => {
                                let extra = 1 + rng.below(16);
                                for _ in 0..extra {
                                    payload.push(rng.next() as u8);
                                }
                            }
                        }
                    }
                    let flags = if rng.below(4) == 0 {
                        base_flags ^ (1 << rng.below(6)) as i32
                    } else {
                        base_flags
                    };
                    let out_len = if rng.below(3) == 0 {
                        1 + rng.below(512)
                    } else {
                        let delta = rng.below(65) as isize - 32;
                        (expected_len as isize + delta).max(1) as usize
                    };
                    (payload, flags, out_len)
                }
                _ => {
                    // Small heavily damaged copies of the valid headers.
                    let (base, _, base_flags) = bases[rng.below(bases.len())];
                    let mut payload = base.to_vec();
                    for _ in 0..4 {
                        if payload.is_empty() {
                            break;
                        }
                        let i = rng.below(payload.len().min(48));
                        payload[i] = rng.next() as u8;
                    }
                    let take = rng.below(payload.len() + 1).min(64);
                    payload.truncate(take);
                    let flags = base_flags;
                    let out_len = 1 + rng.below(256);
                    (payload, flags, out_len)
                }
            };
            let old = run_case(&payload, flags, out_len, false);
            let new = run_case(&payload, flags, out_len, true);
            let context = format!(
                "case {case} payload_len {} flags {flags:#x} out_len {out_len}",
                payload.len()
            );
            assert_ne!(old, Outcome::Panic, "old panicked on {context}");
            assert_ne!(new, Outcome::Panic, "new panicked on {context}");
            if old != new {
                let desc = |outcome: &Outcome| match outcome {
                    Outcome::Ok(bytes) => format!("Ok(len={})", bytes.len()),
                    Outcome::Err(code) => format!("Err({code})"),
                    Outcome::Panic => "Panic".to_string(),
                };
                panic!(
                    "{context}: old {} new {}",
                    desc(&old),
                    desc(&new)
                );
            }
        }
    }

    #[test]
    fn offset_lz_decodes_old_and_new_identically() {
        let (payload, expected) = offset_lz_payload(16);
        let mut new_out = vec![0xEE; expected.len()];
        let mut old_out = vec![0xEE; expected.len()];
        let mut new_scratch = Scratch::new();
        let mut old_scratch = Scratch::new();
        let new = decode_block(&mut new_scratch, &payload, &mut new_out, 0x02, 0, 0, true);
        let old = decode_block(&mut old_scratch, &payload, &mut old_out, 0x02, 0, 0, false);
        assert_eq!(new, Ok(()));
        assert_eq!(old, Ok(()));
        assert_eq!(new_out, expected);
        assert_eq!(old_out, expected);
    }

    #[test]
    fn huffman_lz_decodes_old_and_new_identically() {
        let (payload, expected) = huffman_lz_payload(91);
        let mut new_out = vec![0xEE; expected.len()];
        let mut old_out = vec![0xEE; expected.len()];
        let mut new_scratch = Scratch::new();
        let mut old_scratch = Scratch::new();
        let new = decode_block(&mut new_scratch, &payload, &mut new_out, 0x02, 0, 0, true);
        let old = decode_block(&mut old_scratch, &payload, &mut old_out, 0x02, 0, 0, false);
        assert_eq!(new, Ok(()));
        assert_eq!(old, Ok(()));
        assert_eq!(new_out, expected);
        assert_eq!(old_out, expected);
    }

    #[test]
    fn simple_lz_decodes_old_and_new_identically() {
        let (payload, expected) = simple_lz_payload();
        let mut new_out = vec![0xEE; expected.len()];
        let mut old_out = vec![0xEE; expected.len()];
        let mut new_scratch = Scratch::new();
        let mut old_scratch = Scratch::new();
        let new = decode_block(&mut new_scratch, &payload, &mut new_out, 0x02, 0, 0, true);
        let old = decode_block(&mut old_scratch, &payload, &mut old_out, 0x02, 0, 0, false);
        assert_eq!(new, Ok(()));
        assert_eq!(old, Ok(()));
        assert_eq!(new_out, expected);
        assert_eq!(old_out, expected);
    }
}
