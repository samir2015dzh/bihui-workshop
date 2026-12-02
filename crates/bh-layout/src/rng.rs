//! 原实现排版用到的两个随机数生成器，按位复现。
//!
//! - [`XorShift`]：`j.e`（xorshift128+，`setSeed` 用 murmur3 fmix64 混合），`j.b` 里的静态实例。排版的首字随机位移、
//!   Y 向抖动、各种随机范围、按出现比例选字体都用它。
//! - [`JavaRandom`]：`java.util.Random`（48 位线性同余），`Math.random()` 背后的那个。只有文字框没有
//!   出现比例（`fontChance == null`）时选字体才用。

/// `j.e`。
#[derive(Debug, Clone)]
pub struct XorShift {
    a: i64,
    b: i64,
}

fn fmix64(v: i64) -> i64 {
    let mut x = v as u64;
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^= x >> 33;
    x as i64
}

impl XorShift {
    pub fn with_seed(seed: i64) -> Self {
        let mut r = XorShift { a: 0, b: 0 };
        r.set_seed(seed);
        r
    }

    /// 种子 0 换成 `Long.MIN_VALUE`。
    pub fn set_seed(&mut self, seed: i64) {
        let a = fmix64(if seed == 0 { i64::MIN } else { seed });
        self.a = a;
        self.b = fmix64(a);
    }

    pub fn next_long(&mut self) -> i64 {
        let mut s1 = self.a;
        let s0 = self.b;
        self.a = s0;
        s1 ^= s1 << 23;
        self.b = s1 ^ s0 ^ ((s1 as u64) >> 17) as i64 ^ ((s0 as u64) >> 26) as i64;
        self.b.wrapping_add(s0)
    }

    /// `(float) ((nextLong() >>> 40) * 5.9604645E-8F)`。
    pub fn next_float(&mut self) -> f32 {
        let v = ((self.next_long() as u64) >> 40) as i64;
        (v as f32) * 5.960_464_5e-8_f32
    }

    /// 标准 覆写的 `nextInt(n)`：`(nextLong() >>> 1) % n`，带溢出重抽。n <= 0 时 标准 抛异常，这里 panic。
    pub fn next_int(&mut self, n: i32) -> i32 {
        assert!(n > 0, "n must be positive");
        let n = n as i64;
        loop {
            let v = ((self.next_long() as u64) >> 1) as i64;
            let r = v % n;
            if v.wrapping_sub(r).wrapping_add(n - 1) >= 0 {
                return r as i32;
            }
        }
    }

    /// `j.b.a(int, int)`：`[lo, hi]` 里的整数（注意 `lo == hi` 时仍须调用 `next_int(1)` 推进随机流以）。
    pub fn int_range(&mut self, lo: i32, hi: i32) -> i32 {
        if lo > hi {
            return lo;
        }
        let span = (hi as i64) - (lo as i64) + 1;
        if let Ok(n) = i32::try_from(span) {
            lo.wrapping_add(self.next_int(n))
        } else {
            let r = (self.next_long() as u64) % (span as u64);
            ((lo as i64) + (r as i64)) as i32
        }
    }

    /// `j.b.b(float, float)`：`lo + nextFloat() * (hi - lo)`。
    pub fn float_range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + self.next_float() * (hi - lo)
    }

    /// `j.b.c(float)`：`nextFloat() * v`。
    pub fn times(&mut self, v: f32) -> f32 {
        self.next_float() * v
    }
}

/// `java.util.Random`。
#[derive(Debug, Clone)]
pub struct JavaRandom {
    seed: i64,
}

const MULT: i64 = 0x5_DEEC_E66D;
const MASK: i64 = (1 << 48) - 1;

impl JavaRandom {
    pub fn with_seed(seed: i64) -> Self {
        JavaRandom { seed: (seed ^ MULT) & MASK }
    }

    fn next(&mut self, bits: u32) -> i32 {
        self.seed = (self.seed.wrapping_mul(MULT).wrapping_add(0xB)) & MASK;
        (self.seed >> (48 - bits)) as i32
    }

    /// `nextDouble()`：53 位。
    pub fn next_double(&mut self) -> f64 {
        let hi = (self.next(26) as i64) << 27;
        let lo = self.next(27) as i64;
        (hi + lo) as f64 * (1.0 / (1u64 << 53) as f64)
    }
}

/// 排版时用的两个随机源。对照集里每个用例开始前都把两者设成同一个种子。
#[derive(Debug, Clone)]
pub struct Rngs {
    pub jb: XorShift,
    pub math: JavaRandom,
}

impl Rngs {
    pub fn with_seed(seed: i64) -> Self {
        Rngs { jb: XorShift::with_seed(seed), math: JavaRandom::with_seed(seed) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn java_random_known_values() {
        // new Random(42).nextDouble() 的公认值
        let mut r = JavaRandom::with_seed(42);
        assert_eq!(r.next_double(), 0.7275636800328681);
        assert_eq!(r.next_double(), 0.6832234717598454);
    }

    #[test]
    fn xorshift_ranges() {
        let mut r = XorShift::with_seed(20261127);
        for _ in 0..1000 {
            let f = r.next_float();
            assert!((0.0..1.0).contains(&f));
            let i = r.int_range(1, 3);
            assert!((1..=3).contains(&i));
        }
        assert_eq!(XorShift::with_seed(0).next_long(), XorShift::with_seed(i64::MIN).next_long());
    }
}
