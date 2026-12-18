#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum HiScoaEobType {
    Normal = 0,
    Last = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HiScoaParams {
    pub origin3: i32,
    pub origin5: i32,
    pub origin0: i32,
    pub origin2: i32,
    pub origin4: i32,
}

impl Default for HiScoaParams {
    fn default() -> Self {
        Self {
            origin3: 1,
            origin5: 4,
            origin0: 0,
            origin2: -7,
            origin4: 0,
        }
    }
}

impl HiScoaParams {
    pub fn to_packet_bytes(&self) -> [u8; 8] {
        let o4 = self.origin4 as i16 as u16;
        [
            self.origin3 as i8 as u8,
            self.origin5 as i8 as u8,
            1,
            1,
            self.origin0 as i8 as u8,
            self.origin2 as i8 as u8,
            (o4 & 0xFF) as u8,
            ((o4 >> 8) & 0xFF) as u8,
        ]
    }
}

struct State<'a> {
    input: &'a [u8],
    input_pos: usize,
    output: &'a mut [u8],
    output_bit_size: usize,
    bit_pos: usize,
    line_size: usize,
    n_bytes: usize,
    bytes: [u8; 16],
    origin: [i32; 6],
}

pub struct HiScoaEncoder;

impl HiScoaEncoder {
    pub fn compress_band(
        output: &mut [u8],
        band: &[u8],
        line_size: usize,
        n_lines: usize,
        eob_type: HiScoaEobType,
        custom_params: Option<HiScoaParams>,
    ) -> Result<usize, String> {
        let p = custom_params.unwrap_or_default();
        let num = line_size * n_lines;
        if band.len() < num {
            return Err("Band buffer is smaller than lineSize * nLines.".to_string());
        }
        output.fill(0);
        let ls = line_size as i32;
        let mut state = State {
            input: &band[..num],
            input_pos: 0,
            output,
            output_bit_size: output_len_bits_guard(band, output_len(num)),
            bit_pos: 0,
            line_size,
            n_bytes: 0,
            bytes: [0u8; 16],
            origin: [p.origin0 + ls, 0, p.origin2 + ls, p.origin3, p.origin4, p.origin5],
        };
        state.output_bit_size = state.output.len() * 8;

        while state.input_pos < state.input.len() {
            if !Self::try_write_long_repeat(&mut state) && !Self::try_write_byte_repeat(&mut state) {
                Self::write_simple_byte(&mut state);
            }
        }
        Self::push_bits(&mut state, 254, 8);
        Self::push_bits(&mut state, eob_type as u32, 2);
        let pad_bits = 32 - state.bit_pos % 32;
        Self::push_bits(&mut state, u32::MAX, pad_bits);
        Ok(state.bit_pos / 8)
    }

    fn push_bits(state: &mut State<'_>, bits: u32, mut count: usize) {
        while count > 0 && state.bit_pos < state.output_bit_size {
            let index = state.bit_pos / 8;
            let num = 8 - state.bit_pos % 8;
            let num2 = count.min(num);
            let b: u8 = ((255u32 >> (8 - num2)) << (num - num2)) as u8;
            let num3: u32 = (bits >> (count - num2)) << (num - num2);
            let mut b2 = state.output[index];
            b2 ^= 0x43;
            b2 &= !b;
            b2 |= b & (num3 as u8);
            b2 ^= 0x43;
            state.output[index] = b2;
            state.bit_pos += num2;
            count -= num2;
        }
    }

    #[inline]
    fn try_match(state: &State<'_>, diff: i32) -> usize {
        if diff <= 0 {
            return 0;
        }
        let d = diff as usize;
        let pos = state.input_pos;
        if pos < d || state.line_size == 0 {
            return 0;
        }
        let next_line_end = (pos / state.line_size + 1) * state.line_size;
        let max_end = state.input.len().min(pos + 512 + 127).min(next_line_end);
        let max_len = max_end.saturating_sub(pos);
        if max_len == 0 {
            return 0;
        }
        let a = &state.input[pos..pos + max_len];
        let b = &state.input[pos - d..pos - d + max_len];
        // Chunked u64 comparison gives auto-vectorized / word-at-a-time common prefix speed
        let mut matched = 0usize;
        while matched + 8 <= max_len {
            let va = u64::from_ne_bytes(a[matched..matched + 8].try_into().unwrap());
            let vb = u64::from_ne_bytes(b[matched..matched + 8].try_into().unwrap());
            if va != vb {
                let x = va ^ vb;
                #[cfg(target_endian = "little")]
                {
                    matched += (x.trailing_zeros() / 8) as usize;
                }
                #[cfg(target_endian = "big")]
                {
                    matched += (x.leading_zeros() / 8) as usize;
                }
                return matched;
            }
            matched += 8;
        }
        while matched < max_len && a[matched] == b[matched] {
            matched += 1;
        }
        matched
    }

    #[inline]
    fn find_msb(val: u32) -> usize {
        if val == 0 {
            0
        } else {
            (32 - val.leading_zeros()) as usize
        }
    }

    fn try_write_long_repeat(state: &mut State<'_>) -> bool {
        let mut best_idx = 0usize;
        let mut best_len = 0usize;
        for i in 0..6 {
            let org = state.origin[i];
            if org != 0 {
                let m = Self::try_match(state, org);
                if m > best_len {
                    best_idx = i;
                    best_len = m;
                }
            }
        }
        if best_len > 1 {
            let mut rem = best_len;
            if rem > 127 {
                let hi = (rem / 128) as u32;
                let bits = Self::find_msb(hi) - 1;
                Self::push_bits(state, 252, 8);
                Self::push_bits(state, bits as u32, 2);
                Self::push_bits(state, !hi, bits);
                rem %= 128;
            }
            Self::push_bits(state, 4294967294, best_idx + 1);
            if best_idx == 2 {
                Self::push_bits(state, 0, 1);
            }
            match rem {
                0 => Self::push_bits(state, 63, 6),
                1 => Self::push_bits(state, 0, 2),
                2 => Self::push_bits(state, 3, 3),
                3 => Self::push_bits(state, 2, 3),
                _ => {
                    let count = Self::find_msb(rem as u32) - 1;
                    Self::push_bits(state, 4294967294, count);
                    Self::push_bits(state, !(rem as u32), count);
                }
            }
            if best_idx == 2 {
                state.origin.swap(0, 2);
            }
            if best_idx == 5 {
                state.origin.swap(3, 5);
            }
            state.input_pos += best_len;
            return true;
        }
        false
    }

    fn try_write_byte_repeat(state: &mut State<'_>) -> bool {
        let b = state.input[state.input_pos];
        for i in 0..state.n_bytes {
            if b == state.bytes[i] {
                for j in (1..=i).rev() {
                    state.bytes[j] = state.bytes[j - 1];
                }
                state.bytes[0] = b;
                Self::push_bits(state, 0x20 | (((15 - i) as u32) & 0xF), 6);
                state.input_pos += 1;
                return true;
            }
        }
        false
    }

    fn write_simple_byte(state: &mut State<'_>) {
        let b = state.input[state.input_pos];
        if state.n_bytes < 16 {
            state.n_bytes += 1;
        }
        for j in (1..state.n_bytes).rev() {
            state.bytes[j] = state.bytes[j - 1];
        }
        state.bytes[0] = b;
        if b == 0 {
            Self::push_bits(state, 253, 8);
        } else {
            Self::push_bits(state, 0xD00 | (b as u32), 12);
        }
        state.input_pos += 1;
    }
}

#[inline]
fn output_len_bits_guard(_b: &[u8], n: usize) -> usize {
    n
}
#[inline]
fn output_len(n: usize) -> usize {
    n
}
