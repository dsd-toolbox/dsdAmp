//! The play queue: file order, shuffle rounds and repeat.
//!
//! Pure data. The player thread applies a [`Transport`] to the renderer. Nothing here runs
//! on the output callback.

use std::path::PathBuf;

/// What happens after the current entry ends, or when the listener asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Repeat {
    /// Stop after the last entry of the round.
    #[default]
    Off,
    /// Another round after the last entry.
    All,
    /// The current entry again when it ends. Next and previous still move.
    One,
}

impl Repeat {
    /// The next mode a repeat key selects.
    pub(crate) fn cycle(self) -> Repeat {
        match self {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        }
    }
}

/// What the player should do with a queue change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Transport {
    /// No change.
    None,
    /// The current entry stays. `successor_changed` when the entry that would play next
    /// is a different file, so gapless playback has to open that file instead.
    Keep {
        /// The following entry changed.
        successor_changed: bool,
    },
    /// Make this file-order index current. The player starts it when something is running,
    /// and when the command is a play.
    Goto(usize),
    /// Nothing left to play.
    Stop,
}

/// File order plus the shuffle round and the previous-track history.
#[derive(Clone, Debug)]
pub(crate) struct Playlist {
    entries: Vec<PathBuf>,
    current: Option<usize>,
    shuffle: bool,
    repeat: Repeat,
    /// A permutation of file indexes. Empty when shuffle is off.
    order: Vec<usize>,
    /// Index into `order` of `current`.
    cursor: usize,
    /// Entries actually started, oldest first. The last is the tip when `retrace` is 0.
    history: Vec<usize>,
    /// Steps [`Playlist::previous`] has walked back from the tip.
    retrace: usize,
    seed: u64,
}

impl Playlist {
    pub(crate) fn new() -> Playlist {
        Playlist {
            entries: Vec::new(),
            current: None,
            shuffle: false,
            repeat: Repeat::Off,
            order: Vec::new(),
            cursor: 0,
            history: Vec::new(),
            retrace: 0,
            seed: 0xD5DA_5EED,
        }
    }

    pub(crate) fn entries(&self) -> &[PathBuf] {
        &self.entries
    }

    pub(crate) fn entry(&self, index: usize) -> Option<&PathBuf> {
        self.entries.get(index)
    }

    pub(crate) fn current(&self) -> Option<usize> {
        self.current
    }

    pub(crate) fn shuffling(&self) -> bool {
        self.shuffle
    }

    pub(crate) fn repeating(&self) -> Repeat {
        self.repeat
    }

    /// The file that would play after `index`, or none at the end of a round and while
    /// repeat-one is holding the current entry.
    pub(crate) fn after(&self, index: usize) -> Option<usize> {
        if self.repeat == Repeat::One {
            return None;
        }
        if self.shuffle && self.retrace > 0 {
            if self.current == Some(index) {
                return self.history.get(self.history.len() - self.retrace).copied();
            }
            return None;
        }
        if !self.shuffle {
            return (index + 1 < self.entries.len()).then_some(index + 1);
        }
        let pos = self.order.iter().position(|&i| i == index)?;
        self.order.get(pos + 1).copied()
    }

    pub(crate) fn successor(&self) -> Option<usize> {
        self.current.and_then(|i| self.after(i))
    }

    pub(crate) fn open(&mut self, paths: Vec<PathBuf>) -> Transport {
        self.entries = paths;
        self.history.clear();
        self.retrace = 0;
        self.cursor = 0;
        self.order.clear();
        if self.entries.is_empty() {
            self.current = None;
            return Transport::Stop;
        }
        // The first file plays. A shuffle round puts it first and every other file once after.
        self.current = Some(0);
        if self.shuffle {
            self.build_order();
        }
        Transport::Goto(0)
    }

    /// Replaces the entries like [`Playlist::open`], with `index` current instead of the first
    /// entry, and starts nothing. An index past the end is no index.
    pub(crate) fn load(&mut self, paths: Vec<PathBuf>, index: Option<usize>) {
        let _ = self.open(paths);
        self.current = index.filter(|i| *i < self.entries.len());
        if self.shuffle {
            self.order.clear();
            self.build_order();
        }
    }

    pub(crate) fn enqueue(&mut self, paths: Vec<PathBuf>) -> Transport {
        if paths.is_empty() {
            return Transport::None;
        }
        let before = self.successor_path();
        for path in paths {
            let idx = self.entries.len();
            self.entries.push(path);
            if self.shuffle {
                self.order.push(idx);
            }
        }
        self.kept(before)
    }

    pub(crate) fn remove(&mut self, indexes: &[usize]) -> Transport {
        if self.entries.is_empty() || indexes.is_empty() {
            return Transport::None;
        }
        let mut gone = vec![false; self.entries.len()];
        let mut any = false;
        for &i in indexes {
            if let Some(slot) = gone.get_mut(i) {
                if !*slot {
                    *slot = true;
                    any = true;
                }
            }
        }
        if !any {
            return Transport::None;
        }
        let before = self.successor_path();
        let current_removed = self.current.is_some_and(|i| gone[i]);
        let follow = if current_removed { self.follow_after(&gone) } else { None };
        let map = removal_map(&gone);
        self.entries =
            self.entries.iter().enumerate().filter(|(i, _)| !gone[*i]).map(|(_, p)| p.clone()).collect();
        self.remap(&map);
        if self.entries.is_empty() {
            self.current = None;
            self.order.clear();
            self.history.clear();
            self.retrace = 0;
            return Transport::Stop;
        }
        if current_removed {
            if let Some(old) = follow {
                if let Some(now) = map.get(old).copied().flatten() {
                    self.activate(now);
                    return Transport::Goto(now);
                }
            }
            self.current = None;
            return Transport::Stop;
        }
        self.kept(before)
    }

    pub(crate) fn relocate(&mut self, from: usize, to: usize) -> Transport {
        let len = self.entries.len();
        if from >= len || to >= len || from == to {
            return Transport::None;
        }
        let before = self.successor_path();
        let item = self.entries.remove(from);
        self.entries.insert(to, item);
        let map_one = |i: usize| map_move(i, from, to);
        if self.shuffle {
            for i in &mut self.order {
                *i = map_one(*i);
            }
        }
        for i in &mut self.history {
            *i = map_one(*i);
        }
        if let Some(c) = self.current {
            self.current = Some(map_one(c));
            self.place_cursor();
        }
        self.kept(before)
    }

    pub(crate) fn play_index(&mut self, index: usize) -> Transport {
        if index >= self.entries.len() {
            return Transport::None;
        }
        self.activate(index);
        Transport::Goto(index)
    }

    pub(crate) fn next(&mut self) -> Transport {
        self.advance(false)
    }

    pub(crate) fn previous(&mut self) -> Transport {
        if self.shuffle {
            return self.retrace_back();
        }
        let Some(i) = self.current else { return Transport::None };
        if i == 0 {
            return Transport::None;
        }
        self.current = Some(i - 1);
        Transport::Goto(i - 1)
    }

    /// The entry ended on its own.
    pub(crate) fn natural_end(&mut self) -> Transport {
        if self.repeat == Repeat::One {
            return match self.current {
                Some(i) => Transport::Goto(i),
                None => Transport::Stop,
            };
        }
        self.advance(true)
    }

    pub(crate) fn set_shuffle(&mut self, on: bool) -> Transport {
        if self.shuffle == on {
            return Transport::None;
        }
        let before = self.successor_path();
        self.shuffle = on;
        if on {
            self.build_order();
        } else {
            self.order.clear();
            self.history.clear();
            self.retrace = 0;
            self.cursor = 0;
        }
        self.kept(before)
    }

    pub(crate) fn set_repeat(&mut self, repeat: Repeat) -> Transport {
        if self.repeat == repeat {
            return Transport::None;
        }
        let before = self.successor_path();
        self.repeat = repeat;
        self.kept(before)
    }

    pub(crate) fn cycle_repeat(&mut self) -> Transport {
        self.set_repeat(self.repeat.cycle())
    }

    /// Playback moved to `index` without a new command (gapless hand-off).
    pub(crate) fn observe(&mut self, index: usize) {
        if self.successor() == Some(index) {
            let _ = self.advance(false);
            if self.current == Some(index) {
                return;
            }
        }
        self.activate(index);
    }

    /// The file at `index` is the one a command selected. No history change when it already is.
    pub(crate) fn confirm(&mut self, index: usize) {
        if self.current == Some(index) && self.at_tip(index) {
            return;
        }
        self.activate(index);
    }

    /// `failed` could not be opened. The next entry in the round, without wrapping.
    pub(crate) fn skip_broken(&mut self, failed: usize) -> Option<usize> {
        self.confirm(failed);
        let saved = self.repeat;
        self.repeat = Repeat::Off;
        let next = self.advance(true);
        self.repeat = saved;
        match next {
            Transport::Goto(i) if i != failed => Some(i),
            _ => None,
        }
    }

    pub(crate) fn clear_current(&mut self) {
        self.current = None;
    }

    fn at_tip(&self, index: usize) -> bool {
        if !self.shuffle {
            return true;
        }
        self.retrace == 0
            && self.history.last().copied() == Some(index)
            && self.order.get(self.cursor) == Some(&index)
    }

    fn kept(&self, before: Option<PathBuf>) -> Transport {
        Transport::Keep { successor_changed: before != self.successor_path() }
    }

    fn successor_path(&self) -> Option<PathBuf> {
        self.successor().and_then(|i| self.entries.get(i).cloned())
    }

    fn follow_after(&self, gone: &[bool]) -> Option<usize> {
        let current = self.current?;
        if self.shuffle {
            let pos = self.order.iter().position(|&i| i == current)?;
            return self.order[pos + 1..].iter().copied().find(|&i| !gone[i]);
        }
        ((current + 1)..self.entries.len()).find(|&i| !gone[i])
    }

    fn remap(&mut self, map: &[Option<usize>]) {
        if self.shuffle {
            self.order = self.order.iter().filter_map(|&i| map.get(i).copied().flatten()).collect();
        }
        self.history = self.history.iter().filter_map(|&i| map.get(i).copied().flatten()).collect();
        if self.history.is_empty() {
            self.retrace = 0;
        } else if self.retrace >= self.history.len() {
            self.retrace = self.history.len() - 1;
        }
        self.current = self.current.and_then(|i| map.get(i).copied().flatten());
        self.place_cursor();
    }

    fn place_cursor(&mut self) {
        if !self.shuffle {
            return;
        }
        if let Some(c) = self.current {
            if let Some(pos) = self.order.iter().position(|&x| x == c) {
                self.cursor = pos;
            }
        }
    }

    fn retrace_back(&mut self) -> Transport {
        if self.history.is_empty() {
            return Transport::None;
        }
        let pos = self.history.len() - 1 - self.retrace;
        if pos == 0 {
            return Transport::None;
        }
        self.retrace += 1;
        let i = self.history[self.history.len() - 1 - self.retrace];
        self.current = Some(i);
        self.place_cursor();
        Transport::Goto(i)
    }

    fn advance(&mut self, from_end: bool) -> Transport {
        if self.entries.is_empty() {
            return if from_end { Transport::Stop } else { Transport::None };
        }
        if self.shuffle && self.retrace > 0 {
            self.retrace -= 1;
            let i = self.history[self.history.len() - 1 - self.retrace];
            self.current = Some(i);
            self.place_cursor();
            return Transport::Goto(i);
        }
        if !self.shuffle {
            let Some(i) = self.current else { return Transport::None };
            if i + 1 < self.entries.len() {
                self.current = Some(i + 1);
                return Transport::Goto(i + 1);
            }
            return self.end_of_round(from_end);
        }
        if self.current.is_none() {
            return Transport::None;
        }
        if self.cursor + 1 < self.order.len() {
            self.cursor += 1;
            let i = self.order[self.cursor];
            self.current = Some(i);
            self.history.push(i);
            return Transport::Goto(i);
        }
        self.end_of_round(from_end)
    }

    fn end_of_round(&mut self, from_end: bool) -> Transport {
        if !from_end {
            return Transport::None;
        }
        match self.repeat {
            Repeat::One => match self.current {
                Some(i) => Transport::Goto(i),
                None => Transport::Stop,
            },
            Repeat::Off => Transport::Stop,
            Repeat::All => self.restart_round(),
        }
    }

    fn restart_round(&mut self) -> Transport {
        if self.entries.is_empty() {
            return Transport::Stop;
        }
        if !self.shuffle {
            self.activate(0);
            return Transport::Goto(0);
        }
        let finished = self.current;
        self.current = None;
        self.build_order();
        if let Some(done) = finished {
            if self.order.first().copied() == Some(done) && self.order.len() > 1 {
                self.order.swap(0, 1);
            }
        }
        let Some(&i) = self.order.first() else { return Transport::Stop };
        self.activate(i);
        Transport::Goto(i)
    }

    fn activate(&mut self, index: usize) {
        self.current = Some(index);
        if !self.shuffle {
            return;
        }
        if !self.order.contains(&index) {
            self.build_order();
            return;
        }
        if let Some(pos) = self.order.iter().position(|&i| i == index) {
            self.cursor = pos;
        }
        let keep = self.history.len().saturating_sub(self.retrace);
        self.history.truncate(keep);
        if self.history.last().copied() != Some(index) {
            self.history.push(index);
        }
        self.retrace = 0;
    }

    /// Shuffle with the current entry first and every other entry once after it.
    fn build_order(&mut self) {
        let n = self.entries.len();
        if let Some(c) = self.current {
            let mut rest: Vec<usize> = (0..n).filter(|&i| i != c).collect();
            shuffle_items(&mut self.seed, &mut rest);
            self.order = Vec::with_capacity(n);
            self.order.push(c);
            self.order.extend(rest);
            self.cursor = 0;
            self.history = vec![c];
            self.retrace = 0;
        } else {
            self.order = (0..n).collect();
            shuffle_items(&mut self.seed, &mut self.order);
            self.cursor = 0;
            self.history.clear();
            self.retrace = 0;
        }
    }
}

fn shuffle_items(seed: &mut u64, items: &mut [usize]) {
    if items.len() < 2 {
        return;
    }
    for i in (1..items.len()).rev() {
        *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        let j = (*seed as usize) % (i + 1);
        items.swap(i, j);
    }
}

fn removal_map(gone: &[bool]) -> Vec<Option<usize>> {
    let mut next = 0usize;
    gone.iter()
        .map(|&removed| {
            if removed {
                None
            } else {
                let n = next;
                next += 1;
                Some(n)
            }
        })
        .collect()
}

/// `to` is the index after `from` has been removed.
fn map_move(i: usize, from: usize, to: usize) -> usize {
    if i == from {
        to
    } else if from < to && i > from && i <= to {
        i - 1
    } else if to < from && i >= to && i < from {
        i + 1
    } else {
        i
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(n: usize) -> Vec<PathBuf> {
        (0..n).map(|i| PathBuf::from(format!("t{i}"))).collect()
    }

    fn goto(t: Transport) -> usize {
        match t {
            Transport::Goto(i) => i,
            other => panic!("expected goto, got {other:?}"),
        }
    }

    #[test]
    fn a_loaded_queue_shuffles_from_its_current_entry() {
        let mut p = Playlist::new();
        p.set_shuffle(true);
        p.load(paths(4), Some(2));
        let mut seen = vec![p.current().unwrap()];
        assert_eq!(seen, vec![2]);
        while let Transport::Goto(i) = p.natural_end() {
            seen.push(i);
        }
        seen.sort_unstable();
        assert_eq!(seen, vec![0, 1, 2, 3]);
        p.load(paths(2), Some(2));
        assert_eq!(p.current(), None);
        p.load(Vec::new(), Some(0));
        assert_eq!((p.current(), p.entries().len()), (None, 0));
    }

    #[test]
    fn each_entry_once_per_shuffle_round_and_previous_retraces() {
        let mut p = Playlist::new();
        assert!(matches!(p.open(paths(4)), Transport::Goto(0)));
        assert!(matches!(p.set_shuffle(true), Transport::Keep { .. }));
        let mut seen = vec![p.current().unwrap()];
        while let Transport::Goto(i) = p.natural_end() {
            assert!(!seen.contains(&i), "repeated {i} in {seen:?}");
            seen.push(i);
        }
        seen.sort_unstable();
        assert_eq!(seen, vec![0, 1, 2, 3]);

        let mut q = Playlist::new();
        q.open(paths(4));
        q.set_shuffle(true);
        let a = q.current().unwrap();
        let b = goto(q.next());
        let c = goto(q.next());
        assert_ne!(a, b);
        assert_eq!(q.previous(), Transport::Goto(b));
        assert_eq!(q.previous(), Transport::Goto(a));
        assert_eq!(q.next(), Transport::Goto(b));
        assert_eq!(q.next(), Transport::Goto(c));
    }

    #[test]
    fn repeat_one_holds_and_repeat_all_starts_another_round() {
        let mut p = Playlist::new();
        p.open(paths(2));
        p.set_repeat(Repeat::One);
        assert_eq!(p.successor(), None);
        assert_eq!(p.natural_end(), Transport::Goto(0));
        assert_eq!(p.natural_end(), Transport::Goto(0));
        p.set_repeat(Repeat::Off);
        assert_eq!(p.next(), Transport::Goto(1));
        assert_eq!(p.next(), Transport::None);
        assert_eq!(p.natural_end(), Transport::Stop);

        let mut all = Playlist::new();
        all.open(paths(2));
        all.set_repeat(Repeat::All);
        assert_eq!(all.next(), Transport::Goto(1));
        assert_eq!(all.natural_end(), Transport::Goto(0));
    }

    #[test]
    fn enqueue_remove_and_move_keep_the_current_entry() {
        let mut p = Playlist::new();
        p.open(paths(3));
        assert_eq!(p.next(), Transport::Goto(1));
        let keep = p.enqueue(vec![PathBuf::from("extra")]);
        assert_eq!(p.current(), Some(1));
        assert!(matches!(keep, Transport::Keep { successor_changed: false }));
        assert_eq!(p.entries().len(), 4);

        let removed = p.remove(&[3, 9]);
        assert!(matches!(removed, Transport::Keep { successor_changed: false }));
        assert_eq!(p.current(), Some(1));
        assert_eq!(p.entries().len(), 3);

        let moved = p.relocate(1, 2);
        assert_eq!(p.current(), Some(2));
        assert_eq!(p.entries()[2], PathBuf::from("t1"));
        assert!(matches!(moved, Transport::Keep { .. }));
    }

    #[test]
    fn removing_the_current_entry_follows_the_next_one() {
        let mut p = Playlist::new();
        p.open(paths(3));
        assert_eq!(p.remove(&[0]), Transport::Goto(0));
        assert_eq!(p.current(), Some(0));
        assert_eq!(p.entry(0).map(PathBuf::as_path), Some(std::path::Path::new("t1")));
        assert_eq!(p.entries(), &paths(3)[1..]);
        assert_eq!(p.remove(&[0, 1]), Transport::Stop);
        assert!(p.entries().is_empty());
    }

    #[test]
    fn a_jump_discards_the_retraced_future() {
        let mut p = Playlist::new();
        p.open(paths(4));
        p.set_shuffle(true);
        let a = p.current().unwrap();
        let b = goto(p.next());
        let c = goto(p.next());
        assert_eq!(p.previous(), Transport::Goto(b));
        let jump = (0..4).find(|&i| i != a && i != b && i != c).unwrap();
        assert_eq!(p.play_index(jump), Transport::Goto(jump));
        // The abandoned future (`c`) is gone. Previous returns to the branch point.
        assert_eq!(p.previous(), Transport::Goto(b));
        assert_ne!(p.current(), Some(c));
    }

    #[test]
    fn the_same_seed_shuffles_the_same_way() {
        let once = |seed_steps: bool| {
            let mut p = Playlist::new();
            p.open(paths(6));
            if seed_steps {
                p.set_shuffle(true);
            }
            p.order.clone()
        };
        assert_eq!(once(true), once(true));
    }

    #[test]
    fn repeat_cycles_off_all_one() {
        let mut p = Playlist::new();
        p.open(paths(1));
        assert_eq!(p.repeating(), Repeat::Off);
        p.cycle_repeat();
        assert_eq!(p.repeating(), Repeat::All);
        p.cycle_repeat();
        assert_eq!(p.repeating(), Repeat::One);
        p.cycle_repeat();
        assert_eq!(p.repeating(), Repeat::Off);
    }

    #[test]
    fn map_move_matches_remove_then_insert() {
        let entries = ["a", "b", "c", "d"];
        let mut out = entries.to_vec();
        let item = out.remove(0);
        out.insert(2, item);
        let rebuilt: Vec<_> = (0..4)
            .map(|new_i| {
                let old = (0..4).find(|&old| map_move(old, 0, 2) == new_i).unwrap();
                entries[old]
            })
            .collect();
        assert_eq!(rebuilt, out);
    }
}
