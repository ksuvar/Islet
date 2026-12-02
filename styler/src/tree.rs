//! Our copy of the live visual tree (pure): type, x:Name, parent and owning thread of every element XAML
//! Diagnostics reported, so `under` selectors can look at ancestors and a restyle can revisit elements.

use std::collections::HashMap;

pub struct Node {
    pub parent: u64,
    pub ty: String,
    pub name: String,
    pub thread: u32,
    children: Vec<u64>,
}

#[derive(Default)]
pub struct Tree {
    nodes: HashMap<u64, Node>,
}

impl Tree {
    /// An element was added under `parent` (also a move: it keeps its children).
    pub fn add(&mut self, h: u64, parent: u64, ty: String, name: String, thread: u32) {
        let children = match self.nodes.remove(&h) {
            Some(old) => {
                self.unlink(h, old.parent);
                old.children
            }
            None => Vec::new(),
        };
        self.nodes.insert(h, Node { parent, ty, name, thread, children });
        if let Some(p) = self.nodes.get_mut(&parent) {
            p.children.push(h);
        }
    }

    /// An element left the tree: it and everything under it are forgotten.
    pub fn remove(&mut self, h: u64) {
        if let Some(parent) = self.nodes.get(&h).map(|n| n.parent) {
            self.unlink(h, parent);
        }
        let mut stack = vec![h];
        while let Some(x) = stack.pop() {
            if let Some(n) = self.nodes.remove(&x) {
                stack.extend(n.children);
            }
        }
    }

    fn unlink(&mut self, h: u64, parent: u64) {
        if let Some(p) = self.nodes.get_mut(&parent) {
            p.children.retain(|c| *c != h);
        }
    }

    pub fn get(&self, h: u64) -> Option<&Node> {
        self.nodes.get(&h)
    }

    /// True when some ancestor of `h` passes `f` (bounded walk: a cycle can never hang the UI thread).
    pub fn has_ancestor(&self, h: u64, f: impl Fn(&Node) -> bool) -> bool {
        let mut p = self.nodes.get(&h).map(|n| n.parent);
        for _ in 0..512 {
            match p.and_then(|x| self.nodes.get(&x)) {
                Some(a) if f(a) => return true,
                Some(a) => p = Some(a.parent),
                None => return false,
            }
        }
        false
    }

    pub fn on_thread(&self, thread: u32) -> Vec<u64> {
        self.nodes.iter().filter(|(_, n)| n.thread == thread).map(|(h, _)| *h).collect()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> Tree {
        // 1 Root > 2 Panel > 3 Leaf, and 4 Other on another thread.
        let mut t = Tree::default();
        t.add(1, 0, "Grid".into(), "Root".into(), 7);
        t.add(2, 1, "Border".into(), "Panel".into(), 7);
        t.add(3, 2, "TextBlock".into(), "".into(), 7);
        t.add(4, 0, "Grid".into(), "Other".into(), 8);
        t
    }

    #[test]
    fn ancestors() {
        let t = tree();
        assert!(t.has_ancestor(3, |n| n.name == "Root"));
        assert!(t.has_ancestor(3, |n| n.name == "Panel"));
        assert!(!t.has_ancestor(3, |n| n.name == "Other"));
        assert!(!t.has_ancestor(1, |_| true), "roots have no ancestors");
        assert!(!t.has_ancestor(99, |_| true));
        let mut t7 = t.on_thread(7);
        t7.sort();
        assert_eq!(t7, [1, 2, 3]);
    }

    #[test]
    fn remove_takes_the_subtree() {
        let mut t = tree();
        t.remove(2);
        assert!(t.get(2).is_none() && t.get(3).is_none());
        assert!(t.get(1).is_some());
        assert_eq!(t.len(), 2);
        t.remove(2); // repeated removes are harmless
        t.remove(1);
        assert_eq!(t.len(), 1);
    }

    #[test]
    fn move_keeps_children_and_relinks() {
        let mut t = tree();
        t.add(2, 4, "Border".into(), "Panel".into(), 8); // re-parented under Other
        assert!(t.has_ancestor(3, |n| n.name == "Other"));
        assert!(!t.has_ancestor(3, |n| n.name == "Root"));
        t.remove(1);
        assert!(t.get(3).is_some(), "moved subtree no longer belongs to the old parent");
        t.remove(4);
        assert_eq!(t.len(), 0);
    }

    #[test]
    fn self_cycle_terminates() {
        let mut t = Tree::default();
        t.add(5, 5, "Grid".into(), "".into(), 1);
        assert!(!t.has_ancestor(5, |n| n.name == "x"));
    }
}
