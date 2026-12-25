//! 最近打开过的那份文件，解析好的留着：换张工作表、拖一下滑块不用整份重读。

use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// 文件有没有变：路径、大小、修改时间都一样才算同一份。
pub type Stamp = (String, u64, SystemTime);

/// 读之前先记：读的时候又被改了，下次对不上就会重读。
pub fn stamp(path: &str) -> std::io::Result<Stamp> {
    let m = std::fs::metadata(path)?;
    Ok((path.into(), m.len(), m.modified()?))
}

type Slot<K, V> = Option<(K, Arc<V>)>;

/// 只留一份，换了别的就放掉旧的。
pub struct Kept<K, V>(Arc<Mutex<Slot<K, V>>>);

impl<K, V> Clone for Kept<K, V> {
    fn clone(&self) -> Self {
        Kept(self.0.clone())
    }
}

impl<K, V> Default for Kept<K, V> {
    fn default() -> Self {
        Kept(Arc::default())
    }
}

impl<K: PartialEq, V> Kept<K, V> {
    /// 对得上就用留着的，对不上才读。读的时候别人要用就等着，不会两边各读一遍。
    pub fn get<E>(&self, key: K, load: impl FnOnce() -> Result<V, E>) -> Result<Arc<V>, E> {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((k, v)) = &*slot {
            if *k == key {
                return Ok(v.clone());
            }
        }
        *slot = None;
        let v = Arc::new(load()?);
        *slot = Some((key, v.clone()));
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_once_until_the_key_changes() {
        let k = Kept::<u8, u8>::default();
        let mut n = 0;
        for key in [1, 1, 2, 2, 1] {
            let v = k.get(key, || {
                n += 1;
                Ok::<_, ()>(key * 10)
            });
            assert_eq!(*v.unwrap(), key * 10);
        }
        assert_eq!(n, 3);
        // 读失败了不留东西，下次照样再读
        assert!(k.get(9, || Err("坏了")).is_err());
        assert_eq!(*k.get(9, || Ok::<_, ()>(90)).unwrap(), 90);
    }
}
