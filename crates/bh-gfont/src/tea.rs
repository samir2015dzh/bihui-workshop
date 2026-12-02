//! `.gfont` v5 文件头的分组加密工具：16 轮大端 TEA + 链式分块 + 随机填充 + 2 字节盐 + 7 字节零尾。
//!
//! 本公开仓库不内置任何专有字库密钥；读取或写出加密的 v5 `.gfont` 文件时，通过运行时注入 16 字节密钥：
//! 1. 环境变量 `BIHUI_GFONT_KEY`（支持 32 位十六进制、16 个逗号/空格分隔的字节值，或 16 字节 ASCII）；
//! 2. 或在可执行程序目录、`app/` 目录、当前工作目录或用户配置目录（`~/.bihui-workshop/gfont.key`）放置本地密钥文件。
//!
//! 未配置密钥时，软件仍可正常读写无加密的 v4 及更早版本 `.gfont` 字库。

use std::path::PathBuf;

const DELTA: u32 = 0x9E37_79B9;
const SALT_LEN: usize = 2;
const ZERO_LEN: usize = 7;

/// 配置 16 字节 `.gfont` v5 文件头密钥的环境变量名。
pub const KEY_ENV_VAR: &str = "BIHUI_GFONT_KEY";

/// 本地密钥文件名（放置于程序目录、`app/` 或用户配置目录 `~/.bihui-workshop/` 下）。
pub const KEY_FILE_NAME: &str = "gfont.key";

/// 解析文本形式的 16 字节密钥。
///
/// 支持三种常见表示：
/// - 16 个由逗号或空白分隔的字节值（十进制 `0..=255` 或 `0x` 十六进制）；
/// - 32 位十六进制字符串（允许带可选 `0x` 前缀及 `-`/`:`/空白分隔）；
/// - 恰好 16 字节的 ASCII 字符串。
pub fn parse_key(raw: &str) -> Option<[u8; 16]> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    // 1. 逗号或空白分隔的 16 个字节值（如 `1,2,3,...` 或 `0x01 0x02 ...`）
    if trimmed.contains(',') || trimmed.split_whitespace().count() == 16 {
        let parts: Vec<&str> = trimmed
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty())
            .collect();
        if parts.len() == 16 {
            let mut key = [0u8; 16];
            let mut ok = true;
            for (slot, tok) in key.iter_mut().zip(parts.iter()) {
                let parsed = if let Some(hex) = tok.strip_prefix("0x").or_else(|| tok.strip_prefix("0X")) {
                    u8::from_str_radix(hex, 16).ok()
                } else {
                    tok.parse::<u8>().ok()
                };
                match parsed {
                    Some(v) => *slot = v,
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                return Some(key);
            }
        }
    }

    // 2. 32 位十六进制字符串（允许 0x 前缀以及 - / : / 空格分隔）
    let no_prefix = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")).unwrap_or(trimmed);
    let compact_hex: String = no_prefix
        .chars()
        .filter(|c| !matches!(c, ' ' | '\t' | '\r' | '\n' | '-' | ':'))
        .collect();
    if compact_hex.len() == 32 && compact_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        let mut key = [0u8; 16];
        let hex_bytes = compact_hex.as_bytes();
        for (i, slot) in key.iter_mut().enumerate() {
            let pair = std::str::from_utf8(&hex_bytes[2 * i..2 * i + 2]).ok()?;
            *slot = u8::from_str_radix(pair, 16).ok()?;
        }
        return Some(key);
    }

    // 3. 16 字节原始 ASCII 密钥
    if trimmed.len() == 16 {
        let mut key = [0u8; 16];
        key.copy_from_slice(trimmed.as_bytes());
        return Some(key);
    }

    None
}

/// 从文件原始字节解析 16 字节密钥：先按文本格式解析，若文件本身恰好为 16 字节则直接按原始密钥使用。
pub fn parse_key_bytes(raw: &[u8]) -> Option<[u8; 16]> {
    if let Ok(s) = std::str::from_utf8(raw) {
        if let Some(k) = parse_key(s) {
            return Some(k);
        }
    }
    if raw.len() == 16 {
        let mut key = [0u8; 16];
        key.copy_from_slice(raw);
        return Some(key);
    }
    None
}

fn user_config_key_path() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    let base = if cfg!(target_os = "macos") {
        PathBuf::from(home).join("Library").join("Preferences").join("bihui-workshop")
    } else {
        PathBuf::from(home).join(".bihui-workshop")
    };
    Some(base.join(KEY_FILE_NAME))
}

/// 运行时查找用户自行配置的 `.gfont` v5 文件头密钥。
///
/// 按顺序查找：
/// 1. 环境变量 `BIHUI_GFONT_KEY`；
/// 2. 可执行文件同级目录及其 `app/` 子目录下的 `gfont.key`；
/// 3. 当前工作目录及其 `app/` 子目录下的 `gfont.key`；
/// 4. 用户配置目录 `~/.bihui-workshop/gfont.key`。
pub fn load_runtime_key() -> Option<[u8; 16]> {
    if let Ok(val) = std::env::var(KEY_ENV_VAR) {
        if let Some(k) = parse_key(&val) {
            return Some(k);
        }
    }

    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(KEY_FILE_NAME));
            candidates.push(dir.join("app").join(KEY_FILE_NAME));
        }
    }
    candidates.push(PathBuf::from(KEY_FILE_NAME));
    candidates.push(PathBuf::from("app").join(KEY_FILE_NAME));
    if let Some(cfg) = user_config_key_path() {
        candidates.push(cfg);
    }

    for path in candidates {
        if let Ok(bytes) = std::fs::read(&path) {
            if let Some(k) = parse_key_bytes(&bytes) {
                return Some(k);
            }
        }
    }
    None
}

fn key_words(key: &[u8; 16]) -> [u32; 4] {
    let mut k = [0u32; 4];
    for (i, w) in k.iter_mut().enumerate() {
        *w = u32::from_be_bytes([key[4 * i], key[4 * i + 1], key[4 * i + 2], key[4 * i + 3]]);
    }
    k
}

/// 解密单个 8 字节分组（16 轮大端 TEA）。
fn decipher(block: [u8; 8], k: &[u32; 4]) -> [u8; 8] {
    let mut y = u32::from_be_bytes([block[0], block[1], block[2], block[3]]);
    let mut z = u32::from_be_bytes([block[4], block[5], block[6], block[7]]);
    let mut sum = DELTA.wrapping_mul(16);
    for _ in 0..16 {
        z = z.wrapping_sub(
            (y << 4).wrapping_add(k[2]) ^ y.wrapping_add(sum) ^ (y >> 5).wrapping_add(k[3]),
        );
        y = y.wrapping_sub(
            (z << 4).wrapping_add(k[0]) ^ z.wrapping_add(sum) ^ (z >> 5).wrapping_add(k[1]),
        );
        sum = sum.wrapping_sub(DELTA);
    }
    let mut out = [0u8; 8];
    out[..4].copy_from_slice(&y.to_be_bytes());
    out[4..].copy_from_slice(&z.to_be_bytes());
    out
}

/// 加密单个 8 字节分组（16 轮大端 TEA）。
fn encipher(block: [u8; 8], k: &[u32; 4]) -> [u8; 8] {
    let mut y = u32::from_be_bytes([block[0], block[1], block[2], block[3]]);
    let mut z = u32::from_be_bytes([block[4], block[5], block[6], block[7]]);
    let mut sum = 0u32;
    for _ in 0..16 {
        sum = sum.wrapping_add(DELTA);
        y = y.wrapping_add(
            (z << 4).wrapping_add(k[0]) ^ z.wrapping_add(sum) ^ (z >> 5).wrapping_add(k[1]),
        );
        z = z.wrapping_add(
            (y << 4).wrapping_add(k[2]) ^ y.wrapping_add(sum) ^ (y >> 5).wrapping_add(k[3]),
        );
    }
    let mut out = [0u8; 8];
    out[..4].copy_from_slice(&y.to_be_bytes());
    out[4..].copy_from_slice(&z.to_be_bytes());
    out
}

/// 按分组链式规则加密任意明文（使用指定填充种子，便于确定性回归测试）：
/// `[0x20 | pad]` + `pad` 字节填充 + `2` 字节盐 + `plain` + `7` 个零字节。
pub fn encrypt_with_salt(plain: &[u8], key: &[u8; 16], salt_seed: u8) -> Vec<u8> {
    let k = key_words(key);
    let rem = (plain.len() + 1 + SALT_LEN + ZERO_LEN) % 8;
    let pad = if rem == 0 { 0 } else { 8 - rem };
    let total = 1 + pad + SALT_LEN + plain.len() + ZERO_LEN;
    debug_assert_eq!(total % 8, 0);

    let mut frame = Vec::with_capacity(total);
    frame.push(0x20 | (pad as u8 & 7));
    for i in 0..(pad + SALT_LEN) {
        frame.push(50u8.wrapping_add(salt_seed.wrapping_mul(31)).wrapping_add(i as u8 * 17) & 0x7F);
    }
    frame.extend_from_slice(plain);
    frame.extend_from_slice(&[0u8; ZERO_LEN]);

    let mut out = Vec::with_capacity(total);
    let mut prev_cipher = [0u8; 8];
    let mut prev_state = [0u8; 8];
    for chunk in frame.as_chunks::<8>().0 {
        let mut s = [0u8; 8];
        for i in 0..8 {
            s[i] = chunk[i] ^ prev_cipher[i];
        }
        let mut c = encipher(s, &k);
        for i in 0..8 {
            c[i] ^= prev_state[i];
        }
        out.extend_from_slice(&c);
        prev_cipher = c;
        prev_state = s;
    }
    out
}

/// 加密文件头明文字节流（使用固定种子保证同一输入写出稳定一致）。
pub fn encrypt(plain: &[u8], key: &[u8; 16]) -> Vec<u8> {
    encrypt_with_salt(plain, key, 0x5A)
}

fn block_at(data: &[u8], off: usize) -> Option<[u8; 8]> {
    data.get(off..off + 8).map(|s| {
        let mut b = [0u8; 8];
        b.copy_from_slice(s);
        b
    })
}

/// 解密整段密文。长度不是 8 的倍数、短于 16 字节或填充长度不合理时返回 `None`。
pub fn decrypt(data: &[u8], key: &[u8; 16]) -> Option<Vec<u8>> {
    if data.len() < 16 || !data.len().is_multiple_of(8) {
        return None;
    }
    let k = key_words(key);
    let mut state = decipher(block_at(data, 0)?, &k);
    let pad = (state[0] & 7) as usize;
    let plain_len = data.len().checked_sub(1 + pad + SALT_LEN + ZERO_LEN)?;

    let mut prev_cipher = [0u8; 8];
    let mut cur_cipher = block_at(data, 0)?;
    let mut next = 8usize;
    let mut pos = pad + 1;

    let advance = |state: &mut [u8; 8], prev: &mut [u8; 8], cur: &mut [u8; 8], next: &mut usize| -> Option<()> {
        *prev = *cur;
        *cur = block_at(data, *next)?;
        for i in 0..8 {
            state[i] ^= cur[i];
        }
        *state = decipher(*state, &k);
        *next += 8;
        Some(())
    };

    let mut salt = 0;
    while salt < SALT_LEN {
        if pos < 8 {
            pos += 1;
            salt += 1;
        } else {
            advance(&mut state, &mut prev_cipher, &mut cur_cipher, &mut next)?;
            pos = 0;
        }
    }

    let mut out = Vec::with_capacity(plain_len);
    while out.len() < plain_len {
        if pos < 8 {
            out.push(state[pos] ^ prev_cipher[pos]);
            pos += 1;
        } else {
            advance(&mut state, &mut prev_cipher, &mut cur_cipher, &mut next)?;
            pos = 0;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_key_supports_hex_csv_ascii_and_raw_bytes() {
        assert_eq!(
            parse_key("00112233445566778899aabbccddeeff"),
            Some([0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff])
        );
        assert_eq!(
            parse_key("0x0011-2233-4455-6677-8899-AABB-CCDD-EEFF"),
            Some([0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff])
        );
        assert_eq!(
            parse_key("1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16"),
            Some([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16])
        );
        assert_eq!(parse_key("BIHUI_TEST_KEY01"), Some(*b"BIHUI_TEST_KEY01"));
        assert_eq!(parse_key_bytes(&[7u8; 16]), Some([7u8; 16]));
        assert_eq!(parse_key("too-short"), None);
    }
}
