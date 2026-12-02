//! Revert bookkeeping (pure): the original of every property we changed, so the shell can be put back
//! exactly as it was. Only the FIRST original of an (element, property) pair is kept: a second rule, or a
//! restyle without a revert in between, must never record our own value as the "original".

/// What the property held before we set it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Original {
    /// No local value: revert with ClearProperty (styles / theme resources apply again).
    Unset,
    /// A local value, kept alive as a XAML Diagnostics instance handle: revert with SetProperty.
    Local(u64),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub element: u64,
    pub prop: u32,
    /// UI thread that owns the element (XAML objects are thread-affine).
    pub thread: u32,
    pub original: Original,
}

#[derive(Debug, Default)]
pub struct Ledger {
    recs: Vec<Record>,
}

impl Ledger {
    pub fn has(&self, element: u64, prop: u32) -> bool {
        self.recs.iter().any(|r| r.element == element && r.prop == prop)
    }

    /// Records `r` unless that property already has its original recorded. True when recorded.
    pub fn remember(&mut self, r: Record) -> bool {
        if self.has(r.element, r.prop) {
            return false;
        }
        self.recs.push(r);
        true
    }

    /// Removes and returns `thread`'s records, newest first (undo in reverse order).
    pub fn take_thread(&mut self, thread: u32) -> Vec<Record> {
        let (mut mine, rest): (Vec<Record>, Vec<Record>) = self.recs.drain(..).partition(|r| r.thread == thread);
        self.recs = rest;
        mine.reverse();
        mine
    }

    pub fn len(&self) -> usize {
        self.recs.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(element: u64, prop: u32, thread: u32, original: Original) -> Record {
        Record { element, prop, thread, original }
    }

    #[test]
    fn first_original_wins() {
        let mut l = Ledger::default();
        assert!(l.remember(rec(1, 10, 7, Original::Unset)));
        // A second rule on the same property sees our value as "current": must not replace the original.
        assert!(!l.remember(rec(1, 10, 7, Original::Local(99))));
        assert!(l.remember(rec(1, 11, 7, Original::Local(5))));
        assert!(l.remember(rec(2, 10, 7, Original::Unset)));
        assert_eq!(l.len(), 3);
        assert!(l.has(1, 10) && !l.has(3, 10));
    }

    #[test]
    fn take_thread_reverts_newest_first_and_only_that_thread() {
        let mut l = Ledger::default();
        l.remember(rec(1, 10, 7, Original::Unset));
        l.remember(rec(2, 10, 8, Original::Local(4)));
        l.remember(rec(3, 10, 7, Original::Local(5)));
        let t7 = l.take_thread(7);
        assert_eq!(t7.iter().map(|r| r.element).collect::<Vec<_>>(), [3, 1]);
        assert_eq!(t7[0].original, Original::Local(5));
        assert_eq!(l.len(), 1);
        assert!(l.take_thread(7).is_empty());
        // After a revert the next styling records the (restored) original again.
        assert!(l.remember(rec(1, 10, 7, Original::Unset)));
        assert_eq!(l.take_thread(8), vec![rec(2, 10, 8, Original::Local(4))]);
        assert_eq!(l.len(), 1);
    }
}
