//! 按 float 的精确二进制值、HALF_EVEN 舍到 3 位小数；
//! 负数（含 -0.0 和舍成 0 的负数）保留负号；不分组。

pub fn decimal3(v: f32) -> String {
    if v.is_nan() {
        return "NaN".into();
    }
    let neg = v.is_sign_negative();
    if v.is_infinite() {
        return if neg { "-∞".into() } else { "∞".into() };
    }
    let n = round_thousandths(v.abs());
    format!("{}{}.{:03}", if neg { "-" } else { "" }, n / 1000, n % 1000)
}

/// |v| × 1000 按 HALF_EVEN 取整，用整数做精确运算。
fn round_thousandths(v: f32) -> u128 {
    let bits = v.to_bits();
    let exp_bits = ((bits >> 23) & 0xff) as i32;
    let frac = (bits & 0x7f_ffff) as u128;
    let (mant, exp) = if exp_bits == 0 { (frac, -149) } else { (frac | 0x80_0000, exp_bits - 150) };
    let num = mant * 1000; // < 2^34
    if exp >= 0 {
        // float 最大约 3.4e38，乘 1000 会超出 u128；这么大的坐标不会出现，饱和处理
        return num.checked_shl(exp as u32).filter(|&r| r >> exp == num).unwrap_or(u128::MAX);
    }
    let s = (-exp) as u32;
    if s >= 64 {
        return 0; // num < 2^34，远小于 0.5
    }
    let q = num >> s;
    let r = num & ((1u128 << s) - 1);
    let half = 1u128 << (s - 1);
    if r > half || (r == half && q & 1 == 1) {
        q + 1
    } else {
        q
    }
}

#[cfg(test)]
mod tests {
    use super::decimal3;

    #[test]
    fn edges() {
        assert_eq!(decimal3(0.0), "0.000");
        assert_eq!(decimal3(-0.0), "-0.000");
        assert_eq!(decimal3(0.0625), "0.062");
        assert_eq!(decimal3(0.1875), "0.188");
        assert_eq!(decimal3(1.0005), "1.000");
        assert_eq!(decimal3(-0.00049), "-0.000");
        assert_eq!(decimal3("123456.789".parse().unwrap()), "123456.789");
        assert_eq!(decimal3("-98765.4321".parse().unwrap()), "-98765.430");
    }

    #[test]
    fn rounding_half_even_boundaries() {
        // 0.0005f32 在 IEEE-754 单精度下略大于精确 0.0005，因此进位至 0.001
        assert_eq!(decimal3(0.0005), "0.001");
        assert_eq!(decimal3(0.0625), "0.062");
        assert_eq!(decimal3(0.1875), "0.188");
        assert_eq!(decimal3(0.3125), "0.312");
        assert_eq!(decimal3(12.3456), "12.346");
        assert_eq!(decimal3(-12.3456), "-12.346");
    }
}
