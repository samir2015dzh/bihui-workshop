//! 正文的撤销和重做（笔记、文字、方格三页共用）。
//!
//! 每一步只记「从第几个字起，哪一段换成了哪一段」，不存整篇，长文也不占多少内存。
//! 笔记、方格的「字」就是 `char`，文字页的「字」还带着自己的字体、大小、缩进。

use std::collections::VecDeque;

/// 最多记这么多步。
const MAX_STEPS: usize = 300;
/// 所有步加起来最多记这么多个字，超了丢最早的（最近一步总留着）。
const MAX_ITEMS: usize = 400_000;
/// 连着打的字隔这么久以内算一步。
const JOIN_MS: i64 = 1500;
/// 连着打的字，一步最多这么多个。
const JOIN_LEN: usize = 30;

/// `M` 是改动前后要一起换回去的别的东西（光标、逐行微调……）。
#[derive(Debug, Clone)]
pub struct Step<T, M> {
    pub at: usize,
    pub old: Vec<T>,
    pub new: Vec<T>,
    pub before: M,
    pub after: M,
    time: i64,
}

#[derive(Debug)]
pub struct History<T, M> {
    past: VecDeque<Step<T, M>>,
    future: Vec<Step<T, M>>,
}

impl<T, M> Default for History<T, M> {
    fn default() -> Self {
        History { past: VecDeque::new(), future: Vec::new() }
    }
}

impl<T: Clone + PartialEq, M: Clone> History<T, M> {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.future.is_empty()
    }

    /// 内容从 `old` 变成了 `new`，记一步；没变就不记。`brk` 为真的字（换行）后面另起一步。
    pub fn record(&mut self, old: &[T], new: &[T], before: M, after: M, now: i64, brk: impl Fn(&T) -> bool) {
        let head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
        let tail = old[head..].iter().rev().zip(new[head..].iter().rev()).take_while(|(a, b)| a == b).count();
        let (o, n) = (&old[head..old.len() - tail], &new[head..new.len() - tail]);
        if o.is_empty() && n.is_empty() {
            return;
        }
        self.future.clear();
        // 一次多出来、少掉一两个字的是在打字、按退格；粘贴、删选区总是单独一步
        let typing = o.len() + n.len() <= 2 && (o.is_empty() || n.is_empty());
        if let Some(p) = self.past.back_mut().filter(|p| typing && (0..=JOIN_MS).contains(&(now - p.time))) {
            let ins = o.is_empty() && p.old.is_empty() && head == p.at + p.new.len() && !p.new.last().is_some_and(&brk);
            let back = n.is_empty() && p.new.is_empty() && head + o.len() == p.at;
            let del = n.is_empty() && p.new.is_empty() && head == p.at;
            if (ins || back || del) && p.new.len() + p.old.len() < JOIN_LEN {
                if ins {
                    p.new.extend_from_slice(n);
                } else if back {
                    p.old.splice(0..0, o.iter().cloned());
                    p.at = head;
                } else {
                    p.old.extend_from_slice(o);
                }
                p.after = after;
                p.time = now;
                return;
            }
        }
        self.past.push_back(Step { at: head, old: o.to_vec(), new: n.to_vec(), before, after, time: now });
        let mut size: usize = self.past.iter().map(|s| s.old.len() + s.new.len()).sum();
        while self.past.len() > 1 && (self.past.len() > MAX_STEPS || size > MAX_ITEMS) {
            let s = self.past.pop_front().unwrap();
            size -= s.old.len() + s.new.len();
        }
    }

    /// 退一步：调用方把 `at` 处的 `new` 换回 `old`。
    pub fn undo(&mut self) -> Option<&mut Step<T, M>> {
        let mut s = self.past.pop_back()?;
        // 撤销过的那一步重做回来以后，接着打的字不并进去
        s.time = i64::MIN / 2;
        self.future.push(s);
        self.future.last_mut()
    }

    /// 重做一步：调用方把 `at` 处的 `old` 换成 `new`。
    pub fn redo(&mut self) -> Option<&mut Step<T, M>> {
        let s = self.future.pop()?;
        self.past.push_back(s);
        self.past.back_mut()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct T {
        h: History<char, usize>,
        now: String,
        t: i64,
    }

    impl T {
        fn set(&mut self, s: &str, dt: i64) {
            self.t += dt;
            let c = |s: &str| s.chars().collect::<Vec<_>>();
            self.h.record(&c(&self.now), &c(s), self.now.len(), s.len(), self.t, |c| *c == '\n');
            self.now = s.into();
        }
        fn go(&mut self, undo: bool) -> bool {
            let mut v: Vec<char> = self.now.chars().collect();
            let Some(s) = (if undo { self.h.undo() } else { self.h.redo() }) else { return false };
            let (from, to) = if undo { (&s.new, &s.old) } else { (&s.old, &s.new) };
            assert_eq!(&v[s.at..s.at + from.len()], &from[..], "历史和正文对不上");
            v.splice(s.at..s.at + from.len(), to.iter().copied());
            self.now = v.into_iter().collect();
            true
        }
    }

    #[test]
    fn typing_joins_and_everything_comes_back() {
        let mut t = T { h: History::default(), now: "春眠不觉晓".into(), t: 1_000_000 };
        // 连着打算一步，停一会儿另算；全选后误打一个字单独算
        for (s, dt) in [("春眠不觉晓处", 0), ("春眠不觉晓处处", 300), ("春眠不觉晓处处闻", 5000), ("啊", 100)] {
            t.set(s, dt);
        }
        assert!(t.go(true) && t.now == "春眠不觉晓处处闻");
        assert!(t.go(true) && t.now == "春眠不觉晓处处");
        assert!(t.go(true) && t.now == "春眠不觉晓");
        assert!(!t.go(true) && t.h.can_redo());
        while t.go(false) {}
        assert_eq!(t.now, "啊");
        t.go(true);
        // 退格连着算一步，插在中间的、换行后面的不乱并
        for s in ["春眠不觉晓处处", "春眠不觉晓处", "春眠不觉晓处\n", "春眠不觉晓处\n夜", "春眠风不觉晓处\n夜"] {
            t.set(s, 200);
        }
        assert!(!t.h.can_redo(), "改过以后不能再重做");
        let mut seen = vec![];
        while t.go(true) {
            seen.push(t.now.clone());
        }
        assert_eq!(seen[..4], ["春眠不觉晓处\n夜", "春眠不觉晓处\n", "春眠不觉晓处", "春眠不觉晓处处闻"]);
        assert_eq!(t.now, "春眠不觉晓");
    }

    /// 随便改几百次，全退回去、全重做，都要和当时一模一样。
    #[test]
    fn random_edits_round_trip() {
        let mut t = T { h: History::default(), now: "一二三一二三".into(), t: 0 };
        let mut r = 7u64;
        let mut rnd = |n: usize| {
            r = r.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (r >> 33) as usize % n.max(1)
        };
        let first = t.now.clone();
        for _ in 0..250 {
            let mut v: Vec<char> = t.now.chars().collect();
            let a = rnd(v.len() + 1);
            let b = (a + rnd(3)).min(v.len());
            let ins: Vec<char> = (0..rnd(3)).map(|_| ['一', '二', '三', '\n'][rnd(4)]).collect();
            v.splice(a..b, ins);
            t.set(&v.into_iter().collect::<String>(), rnd(2500) as i64);
        }
        let last = t.now.clone();
        while t.go(true) {}
        assert_eq!(t.now, first);
        while t.go(false) {}
        assert_eq!(t.now, last);
    }

    #[test]
    fn memory_is_bounded() {
        let mut h: History<char, ()> = History::default();
        let big = vec!['字'; MAX_ITEMS];
        h.record(&[], &big, (), (), 0, |_| false);
        assert!(h.can_undo(), "再大也留最近一步");
        h.record(&big, &big[1..], (), (), 9999, |_| false);
        assert_eq!(h.past.len(), 1);
        for i in 0..MAX_STEPS * 2 {
            h.record(&['a'], &['b'], (), (), i as i64 * 9999, |_| false);
        }
        assert_eq!(h.past.len(), MAX_STEPS);
    }
}
