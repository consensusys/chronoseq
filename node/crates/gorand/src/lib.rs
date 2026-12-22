//! The pseudo-random generator and the samplers of Go's `math/rand`, and Go's `math.Exp`
//! and `math.Log` as computed on x86-64, reproduced bit for bit.
//!
//! The emulation draws its delays, workload and leader permutations from seeded streams.
//! Runs are compared across implementations by their seeds, so the streams must not
//! depend on the language or on the C library: this crate is therefore self-contained.
//!
//! The generator is the additive lagged Fibonacci generator of D. P. Mitchell and
//! J. A. Reeds; the normal and exponential samplers use the ziggurat method of
//! Marsaglia and Tsang. Algorithms and tables are those of the Go standard library
//! (Copyright 2009 The Go Authors, BSD-style license, see LICENSE-GO).

mod tables;
use tables::{FE, FN, KE, KN, RNG_COOKED, WE, WN};

const RNG_LEN: usize = 607;
const RNG_TAP: usize = 273;
const RNG_MASK: u64 = (1 << 63) - 1;
const INT32_MAX: i64 = (1 << 31) - 1;

mod sort;
pub use sort::sort_slice;

/// A seeded generator with the methods of Go's `*rand.Rand` over `rand.NewSource(seed)`.
#[derive(Clone)]
pub struct GoRand {
    tap: usize,
    feed: usize,
    vec: Box<[i64; RNG_LEN]>,
    read_val: i64,
    read_pos: i8,
}

fn seedrand(x: i32) -> i32 {
    const A: i32 = 48271;
    const Q: i32 = 44488;
    const R: i32 = 3399;
    let hi = x / Q;
    let lo = x % Q;
    let mut x = A * lo - R * hi;
    if x < 0 {
        x += INT32_MAX as i32;
    }
    x
}

impl GoRand {
    /// `rand.New(rand.NewSource(seed))`.
    pub fn new(seed: i64) -> GoRand {
        let mut seed = seed % INT32_MAX;
        if seed < 0 {
            seed += INT32_MAX;
        }
        if seed == 0 {
            seed = 89482311;
        }
        let mut vec = Box::new([0i64; RNG_LEN]);
        let mut x = seed as i32;
        for i in -20i32..RNG_LEN as i32 {
            x = seedrand(x);
            if i >= 0 {
                let mut u = (x as i64) << 40;
                x = seedrand(x);
                u ^= (x as i64) << 20;
                x = seedrand(x);
                u ^= x as i64;
                u ^= RNG_COOKED[i as usize];
                vec[i as usize] = u;
            }
        }
        GoRand { tap: 0, feed: RNG_LEN - RNG_TAP, vec, read_val: 0, read_pos: 0 }
    }

    /// Fills `p` with random bytes as Go's `Rand.Read` does (seven bytes per 63-bit value).
    pub fn read(&mut self, p: &mut [u8]) {
        let mut pos = self.read_pos;
        let mut val = self.read_val;
        for b in p.iter_mut() {
            if pos == 0 {
                val = self.int63();
                pos = 7;
            }
            *b = val as u8;
            val >>= 8;
            pos -= 1;
        }
        self.read_pos = pos;
        self.read_val = val;
    }

    #[inline]
    pub fn uint64(&mut self) -> u64 {
        self.tap = if self.tap == 0 { RNG_LEN - 1 } else { self.tap - 1 };
        self.feed = if self.feed == 0 { RNG_LEN - 1 } else { self.feed - 1 };
        let x = self.vec[self.feed].wrapping_add(self.vec[self.tap]);
        self.vec[self.feed] = x;
        x as u64
    }

    #[inline]
    pub fn int63(&mut self) -> i64 {
        (self.uint64() & RNG_MASK) as i64
    }

    #[inline]
    pub fn uint32(&mut self) -> u32 {
        (self.int63() >> 31) as u32
    }

    #[inline]
    pub fn int31(&mut self) -> i32 {
        (self.int63() >> 32) as i32
    }

    pub fn int63n(&mut self, n: i64) -> i64 {
        assert!(n > 0, "invalid argument to int63n");
        if n & (n - 1) == 0 {
            return self.int63() & (n - 1);
        }
        let max = ((1u64 << 63) - 1 - (1u64 << 63) % (n as u64)) as i64;
        let mut v = self.int63();
        while v > max {
            v = self.int63();
        }
        v % n
    }

    pub fn int31n(&mut self, n: i32) -> i32 {
        assert!(n > 0, "invalid argument to int31n");
        if n & (n - 1) == 0 {
            return self.int31() & (n - 1);
        }
        let max = ((1u32 << 31) - 1 - (1u32 << 31) % (n as u32)) as i32;
        let mut v = self.int31();
        while v > max {
            v = self.int31();
        }
        v % n
    }

    /// The unexported `int31n` of Go (multiply-and-shift), which `Shuffle` uses.
    fn int31n_fast(&mut self, n: i32) -> i32 {
        let mut v = self.uint32();
        let mut prod = (v as u64) * (n as u64);
        let mut low = prod as u32;
        if low < n as u32 {
            let thresh = (n as u32).wrapping_neg() % (n as u32);
            while low < thresh {
                v = self.uint32();
                prod = (v as u64) * (n as u64);
                low = prod as u32;
            }
        }
        (prod >> 32) as i32
    }

    /// `Intn`: a uniform integer in `[0, n)`.
    pub fn intn(&mut self, n: usize) -> usize {
        assert!(n > 0, "invalid argument to intn");
        if n <= (1usize << 31) - 1 {
            self.int31n(n as i32) as usize
        } else {
            self.int63n(n as i64) as usize
        }
    }

    /// `Float64`: a uniform number in `[0, 1)`.
    pub fn float64(&mut self) -> f64 {
        loop {
            let f = self.int63() as f64 / 9223372036854775808.0;
            if f != 1.0 {
                return f;
            }
        }
    }

    /// `Perm`: a random permutation of `0..n`.
    pub fn perm(&mut self, n: usize) -> Vec<usize> {
        let mut m = vec![0usize; n];
        for i in 0..n {
            let j = self.intn(i + 1);
            m[i] = m[j];
            m[j] = i;
        }
        m
    }

    /// `Shuffle` over a slice.
    pub fn shuffle<T>(&mut self, v: &mut [T]) {
        let mut i = v.len() as i64 - 1;
        while i > (1i64 << 31) - 1 - 1 {
            let j = self.int63n(i + 1);
            v.swap(i as usize, j as usize);
            i -= 1;
        }
        while i > 0 {
            let j = self.int31n_fast((i + 1) as i32);
            v.swap(i as usize, j as usize);
            i -= 1;
        }
    }

    /// `ExpFloat64`: an exponentially distributed number with rate 1.
    pub fn exp_float64(&mut self) -> f64 {
        const RE: f64 = 7.69711747013104972;
        loop {
            let j = self.uint32();
            let i = (j & 0xFF) as usize;
            let x = j as f64 * WE[i] as f64;
            if j < KE[i] {
                return x;
            }
            if i == 0 {
                return RE - go_log(self.float64());
            }
            if FE[i] + (self.float64() as f32) * (FE[i - 1] - FE[i]) < go_exp(-x) as f32 {
                return x;
            }
        }
    }

    /// `NormFloat64`: a standard normal number.
    pub fn norm_float64(&mut self) -> f64 {
        const RN: f64 = 3.442619855899;
        loop {
            let j = self.uint32() as i32;
            let i = (j & 0x7F) as usize;
            let mut x = j as f64 * WN[i] as f64;
            if j.unsigned_abs() < KN[i] {
                return x;
            }
            if i == 0 {
                loop {
                    x = -go_log(self.float64()) * (1.0 / RN);
                    let y = -go_log(self.float64());
                    if y + y >= x * x {
                        break;
                    }
                }
                if j > 0 {
                    return RN + x;
                }
                return -RN - x;
            }
            if FN[i] + (self.float64() as f32) * (FN[i - 1] - FN[i]) < go_exp(-0.5 * x * x) as f32 {
                return x;
            }
        }
    }
}

/// `math.Exp` as Go computes it on x86-64 processors with FMA (the method of N. Shibata,
/// "Efficient evaluation methods of elementary functions suitable for SIMD computation",
/// 2010): the operations of `exp_amd64.s`, in its order, with its fused multiply-adds.
pub fn go_exp(x: f64) -> f64 {
    const LOG2E: f64 = 1.4426950408889634073599246810018920;
    const LN2U: f64 = 0.69314718055966295651160180568695068359375;
    const LN2L: f64 = 0.28235290563031577122588448175013436025525412068e-12;
    const OVERFLOW: f64 = 7.09782712893384e+02;
    let bits = x.to_bits();
    if bits & 0x7FFF_FFFF_FFFF_FFFF >= 0x7FF0_0000_0000_0000 {
        // NaN or +Inf: x; -Inf: 0
        return if bits == 0xFFF0_0000_0000_0000 { 0.0 } else { x };
    }
    if x > OVERFLOW {
        return f64::INFINITY;
    }
    let kf = (LOG2E * x).round_ties_even();
    let k = kf as i32;
    let mut r = (-kf).mul_add(LN2U, x);
    r = (-kf).mul_add(LN2L, r);
    r *= 0.0625;
    let mut p = 2.4801587301587301587e-5_f64;
    p = r.mul_add(p, 1.9841269841269841270e-4);
    p = r.mul_add(p, 1.3888888888888888889e-3);
    p = r.mul_add(p, 8.3333333333333333333e-3);
    p = r.mul_add(p, 4.1666666666666666667e-2);
    p = r.mul_add(p, 1.6666666666666666667e-1);
    p = r.mul_add(p, 0.5);
    p = r.mul_add(p, 1.0);
    let mut y = r * p;
    let mut t = y + 2.0;
    y *= t;
    t = y + 2.0;
    y *= t;
    t = y + 2.0;
    y *= t;
    t = y + 2.0;
    y = t.mul_add(y, 1.0);
    // y * 2^k
    let mut e = k + 0x3FF;
    if e <= 0 {
        if e < -52 {
            return 0.0;
        }
        e += 0x3FE;
        y *= f64::from_bits((e as u64) << 52);
        return y * f64::from_bits(1u64 << 52);
    }
    if e >= 0x7FF {
        return f64::INFINITY;
    }
    y * f64::from_bits((e as u64) << 52)
}

/// `math.Log` as Go computes it on x86-64 (`log_amd64.s`, the FreeBSD algorithm).
pub fn go_log(x: f64) -> f64 {
    const HSQRT2: f64 = 7.07106781186547524401e-01;
    const LN2_HI: f64 = 6.93147180369123816490e-01;
    const LN2_LO: f64 = 1.90821492927058770002e-10;
    const L1: f64 = 6.666666666666735130e-01;
    const L2: f64 = 3.999999999940941908e-01;
    const L3: f64 = 2.857142874366239149e-01;
    const L4: f64 = 2.222219843214978396e-01;
    const L5: f64 = 1.818357216161805012e-01;
    const L6: f64 = 1.531383769920937332e-01;
    const L7: f64 = 1.479819860511658591e-01;
    let bits = x.to_bits();
    if bits & 0x7FFF_FFFF_FFFF_FFFF == 0 {
        return f64::NEG_INFINITY;
    }
    if (bits as i64) < 0 {
        return f64::from_bits(0x7FF8_0000_0000_0001);
    }
    if bits >= 0x7FF0_0000_0000_0000 {
        return x;
    }
    let mut f1 = f64::from_bits((bits & 0x000F_FFFF_FFFF_FFFF) | 0x3FE0_0000_0000_0000);
    let mut k = (((bits >> 52) & 0x7FF) as i32 - 0x3FE) as f64;
    if !(HSQRT2 < f1) {
        k -= 1.0;
        f1 *= 2.0;
    }
    let f = f1 - 1.0;
    let s = f / (2.0 + f);
    let s2 = s * s;
    let s4 = s2 * s2;
    let t1 = s2 * (L1 + s4 * (L3 + s4 * (L5 + s4 * L7)));
    let t2 = s4 * (L2 + s4 * (L4 + s4 * L6));
    let r = t1 + t2;
    let hfsq = 0.5 * f * f;
    k * LN2_HI - ((hfsq - (s * (hfsq + r) + k * LN2_LO)) - f)
}

/// `strconv.FormatFloat(x, 'g', prec, 64)`: at most `prec` significant digits, trailing zeros
/// removed, exponent notation if the exponent is below -4 or at least `prec`.
pub fn format_g(x: f64, prec: usize) -> String {
    if x.is_nan() {
        return "NaN".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "+Inf".to_string() } else { "-Inf".to_string() };
    }
    let prec = prec.max(1);
    // correctly rounded to prec significant digits: d.ddddde[-]x
    let e = format!("{:.*e}", prec - 1, x);
    let (mant, exp) = e.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let neg = mant.starts_with('-');
    let digits: String = mant.chars().filter(|c| c.is_ascii_digit()).collect();
    let digits = digits.trim_end_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    if exp < -4 || exp >= prec as i32 {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push(if exp < 0 { '-' } else { '+' });
        out.push_str(&format!("{:02}", exp.abs()));
    } else if exp < 0 {
        out.push_str("0.");
        for _ in 0..(-exp - 1) {
            out.push('0');
        }
        out.push_str(digits);
    } else {
        let int_len = exp as usize + 1;
        if digits.len() <= int_len {
            out.push_str(digits);
            for _ in digits.len()..int_len {
                out.push('0');
            }
        } else {
            out.push_str(&digits[..int_len]);
            out.push('.');
            out.push_str(&digits[int_len..]);
        }
    }
    out
}

/// Formats x as Go's `%g` verb does: the shortest representation that parses back to x,
/// with an exponent below 1e-4 and from 1e6.
pub fn format_g_shortest(x: f64) -> String {
    if x.is_nan() {
        return "NaN".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "+Inf".to_string() } else { "-Inf".to_string() };
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0".to_string() } else { "0".to_string() };
    }
    // shortest digits and decimal exponent from Rust's shortest formatting
    let e = format!("{:e}", x.abs());
    let (mant, exp) = e.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let nd = digits.len() as i32;
    let neg = if x < 0.0 { "-" } else { "" };
    // Go uses precision 6 for this decision when the form is the shortest
    let eprec = 6;
    // %e is used if the exponent is less than -4 or not less than eprec
    if exp < -4 || exp >= eprec {
        let mut s = String::from(neg);
        s.push_str(&digits[..1]);
        if nd > 1 {
            s.push('.');
            s.push_str(&digits[1..]);
        }
        s.push('e');
        s.push(if exp < 0 { '-' } else { '+' });
        let a = exp.abs();
        if a < 10 {
            s.push('0');
        }
        s.push_str(&a.to_string());
        return s;
    }
    let mut s = String::from(neg);
    if exp < 0 {
        s.push_str("0.");
        for _ in 0..(-exp - 1) {
            s.push('0');
        }
        s.push_str(&digits);
    } else {
        let int_len = (exp + 1) as usize;
        if digits.len() <= int_len {
            s.push_str(&digits);
            for _ in digits.len()..int_len {
                s.push('0');
            }
        } else {
            s.push_str(&digits[..int_len]);
            s.push('.');
            s.push_str(&digits[int_len..]);
        }
    }
    s
}
