//! 按 float 的精确二进制值、HALF_EVEN 舍到 3 位小数；
//! 负数（含 -0.0 和舍成 0 的负数）保留负号；不分组。

pub fn decimal3(v: f32) -> String {
    let mut s = String::with_capacity(12);
    push_decimal3(&mut s, v);
    s
}

/// [`decimal3`] 直接接在 `out` 后面写：一页几万个坐标，不为每个数另开一段内存。
pub fn push_decimal3(out: &mut String, v: f32) {
    if v.is_nan() {
        return out.push_str("NaN");
    }
    let neg = v.is_sign_negative();
    let a = v.abs();
    if a >= 8_388_608.0 {
        // 2^23 以上的单精度数都是整数
        let sign = if neg { "-" } else { "" };
        if a.is_infinite() {
            out.push_str(sign);
            out.push('∞');
        } else {
            out.push_str(&format!("{sign}{a:.0}.000"));
        }
        return;
    }
    let n = round_thousandths(a);
    // 最长 `-8388608.000`
    let mut buf = [b'0'; 12];
    let mut i = buf.len();
    let mut put = |c: u8| {
        i -= 1;
        buf[i] = c;
    };
    let (mut int, frac) = (n / 1000, n % 1000);
    put(b'0' + (frac % 10) as u8);
    put(b'0' + (frac / 10 % 10) as u8);
    put(b'0' + (frac / 100) as u8);
    put(b'.');
    loop {
        put(b'0' + (int % 10) as u8);
        int /= 10;
        if int == 0 {
            break;
        }
    }
    if neg {
        put(b'-');
    }
    out.extend(buf[i..].iter().map(|&c| char::from(c)));
}

/// 0 ≤ v < 2^23 时 v × 1000 按 HALF_EVEN 取整，用整数做精确运算。
fn round_thousandths(v: f32) -> u64 {
    let bits = v.to_bits();
    let exp_bits = bits >> 23;
    let frac = u64::from(bits & 0x7f_ffff);
    let (mant, s) = if exp_bits == 0 { (frac, 149) } else { (frac | 0x80_0000, 150 - exp_bits) };
    if s >= 64 {
        return 0; // 尾数乘 1000 不到 2^34，远小于 0.5
    }
    let num = mant * 1000;
    let q = num >> s;
    let r = num & ((1 << s) - 1);
    let half = 1 << (s - 1);
    q + u64::from(r > half || (r == half && q & 1 == 1))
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
