//! 大端二进制读写辅助模块（含改良 UTF-8 长度前缀字符串编码）。

use crate::Error;

#[derive(Clone)]
pub(crate) struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Reader { data, pos: 0 }
    }

    pub fn pos(&self) -> usize {
        self.pos
    }

    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.data.len()).ok_or(Error::Truncated(self.pos))?;
        let s = &self.data[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    pub fn u16(&mut self) -> Result<u16, Error> {
        let b = self.bytes(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    pub fn i32(&mut self) -> Result<i32, Error> {
        let b = self.bytes(4)?;
        Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn f32(&mut self) -> Result<f32, Error> {
        let b = self.bytes(4)?;
        Ok(f32::from_bits(u32::from_be_bytes([b[0], b[1], b[2], b[3]])))
    }

    /// 非负的 int 长度。
    pub fn len(&mut self) -> Result<usize, Error> {
        let at = self.pos;
        let n = self.i32()?;
        usize::try_from(n).map_err(|_| Error::BadLength(at, n))
    }

    /// `DataInputStream.readUTF`：2 字节长度 + 改良 UTF-8（U+0000 写成 C0 80，补充平面字符按代理对各写 3 字节）。
    pub fn utf(&mut self) -> Result<String, Error> {
        let at = self.pos;
        let n = self.u16()? as usize;
        let b = self.bytes(n)?;
        decode_modified_utf8(b).ok_or(Error::BadUtf(at))
    }
}

pub(crate) fn decode_modified_utf8(b: &[u8]) -> Option<String> {
    let mut units: Vec<u16> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c & 0x80 == 0 {
            units.push(c as u16);
            i += 1;
        } else if c & 0xE0 == 0xC0 {
            let c2 = *b.get(i + 1)?;
            if c2 & 0xC0 != 0x80 {
                return None;
            }
            units.push((((c & 0x1F) as u16) << 6) | (c2 & 0x3F) as u16);
            i += 2;
        } else if c & 0xF0 == 0xE0 {
            let c2 = *b.get(i + 1)?;
            let c3 = *b.get(i + 2)?;
            if c2 & 0xC0 != 0x80 || c3 & 0xC0 != 0x80 {
                return None;
            }
            units.push((((c & 0x0F) as u16) << 12) | (((c2 & 0x3F) as u16) << 6) | (c3 & 0x3F) as u16);
            i += 3;
        } else {
            return None;
        }
    }
    Some(String::from_utf16_lossy(&units))
}

pub(crate) struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    pub fn new() -> Self {
        Writer { buf: Vec::new() }
    }

    pub fn with_capacity(cap: usize) -> Self {
        Writer { buf: Vec::with_capacity(cap) }
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    pub fn bytes(&mut self, s: &[u8]) {
        self.buf.extend_from_slice(s);
    }

    pub fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    pub fn i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    pub fn f32(&mut self, v: f32) {
        self.buf.extend_from_slice(&v.to_bits().to_be_bytes());
    }

    /// `DataOutputStream.writeUTF`：2 字节大端字节长度 + 改良 UTF-8。
    pub fn utf(&mut self, s: &str) -> Result<(), Error> {
        let encoded = encode_modified_utf8(s);
        let len = u16::try_from(encoded.len()).map_err(|_| {
            Error::BadLength(self.buf.len(), i32::try_from(encoded.len()).unwrap_or(i32::MAX))
        })?;
        self.u16(len);
        self.bytes(&encoded);
        Ok(())
    }
}

pub(crate) fn encode_modified_utf8(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    for u in s.encode_utf16() {
        if (0x0001..=0x007F).contains(&u) {
            out.push(u as u8);
        } else if u == 0 || u <= 0x07FF {
            out.push(0xC0 | ((u >> 6) as u8 & 0x1F));
            out.push(0x80 | (u as u8 & 0x3F));
        } else {
            out.push(0xE0 | ((u >> 12) as u8 & 0x0F));
            out.push(0x80 | ((u >> 6) as u8 & 0x3F));
            out.push(0x80 | (u as u8 & 0x3F));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{decode_modified_utf8, encode_modified_utf8, Reader, Writer};

    #[test]
    fn modified_utf8() {
        assert_eq!(decode_modified_utf8(b"abc").unwrap(), "abc");
        assert_eq!(decode_modified_utf8(&[0xC0, 0x80]).unwrap(), "\0");
        assert_eq!(decode_modified_utf8("笔绘".as_bytes()).unwrap(), "笔绘");
        // U+1F600 按代理对 D83D DE00 各写 3 字节
        assert_eq!(decode_modified_utf8(&[0xED, 0xA0, 0xBD, 0xED, 0xB8, 0x80]).unwrap(), "\u{1F600}");
        assert!(decode_modified_utf8(&[0xFF]).is_none());

        for sample in ["", "abc", "a\0b", "笔绘手写体", "😀汉字123"] {
            let enc = encode_modified_utf8(sample);
            assert_eq!(decode_modified_utf8(&enc).as_deref(), Some(sample));
            let mut w = Writer::new();
            w.utf(sample).unwrap();
            let bytes = w.into_bytes();
            let mut r = Reader::new(&bytes);
            assert_eq!(r.utf().unwrap(), sample);
        }
    }
}
