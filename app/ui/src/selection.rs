//! The selection of the message list, by message id (indices shift when mail leaves the
//! list): one message, or several with Cmd/Ctrl-click, Shift-click ranges, Shift+J/K and
//! select all; Escape clears it. `focus` is the row the keyboard is on; `anchor` where a Shift
//! range starts.
//! Pure logic over the list's order, so it is tested without a browser.

use std::collections::HashSet;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Selection {
    selected: HashSet<i64>,
    anchor: Option<i64>,
    focus: Option<i64>,
}

impl Selection {
    /// Just `id`, which is also the anchor and the focus.
    pub(crate) fn single(id: i64) -> Self {
        Self {
            selected: HashSet::from([id]),
            anchor: Some(id),
            focus: Some(id),
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.selected.len()
    }

    pub(crate) fn contains(&self, id: i64) -> bool {
        self.selected.contains(&id)
    }

    pub(crate) fn focus(&self) -> Option<i64> {
        self.focus
    }

    /// The one selected message, if exactly one is selected.
    pub(crate) fn only(&self) -> Option<i64> {
        match self.selected.len() {
            1 => self.selected.iter().next().copied(),
            _ => None,
        }
    }

    /// The selected ids in list order. Ids the list no longer has (a sync removed them, or
    /// the list has not loaded again yet) are left out: an action must never reach mail the
    /// user cannot see.
    pub(crate) fn in_order(&self, order: &[i64]) -> Vec<i64> {
        order
            .iter()
            .copied()
            .filter(|id| self.selected.contains(id))
            .collect()
    }

    /// Cmd/Ctrl-click: adds or removes `id`; it becomes the anchor and the focus.
    pub(crate) fn toggle(&mut self, id: i64) {
        if !self.selected.remove(&id) {
            self.selected.insert(id);
        }
        self.anchor = Some(id);
        self.focus = Some(id);
    }

    /// Shift-click: selects the rows from the anchor to `id` (just `id` without an anchor in
    /// the list); the anchor stays.
    pub(crate) fn extend_to(&mut self, order: &[i64], id: i64) {
        let position = |wanted: i64| order.iter().position(|known| *known == wanted);
        let (Some(anchor), Some(target)) = (self.anchor.and_then(position), position(id)) else {
            *self = Self::single(id);
            return;
        };
        let (first, last) = (anchor.min(target), anchor.max(target));
        self.selected = order[first..=last].iter().copied().collect();
        self.focus = Some(id);
    }

    /// j/k and the arrow keys: the focus moves by `step` rows; with `extend` (Shift) the range
    /// from the anchor follows it, else only the new row is selected. None at either end.
    pub(crate) fn step(&mut self, order: &[i64], step: isize, extend: bool) -> Option<i64> {
        let current = self
            .focus
            .and_then(|focus| order.iter().position(|id| *id == focus));
        let next = match current {
            None => 0,
            Some(index) => index.checked_add_signed(step)?,
        };
        let id = *order.get(next)?;
        if extend && current.is_some() {
            self.extend_to(order, id);
        } else {
            *self = Self::single(id);
        }
        Some(id)
    }

    /// Cmd/Ctrl-A: every row; the focus stays.
    pub(crate) fn select_all(&mut self, order: &[i64]) {
        self.selected = order.iter().copied().collect();
        if self.anchor.is_none() {
            self.anchor = order.first().copied();
        }
        if self.focus.is_none() {
            self.focus = order.first().copied();
        }
    }

    /// Escape: nothing stays selected, but the keyboard keeps its row, so j/k go on from
    /// there.
    pub(crate) fn clear(&mut self) {
        self.selected.clear();
        self.anchor = self.focus;
    }

    /// Drops the ids no longer in the list (after it loaded again).
    pub(crate) fn keep_listed(&mut self, order: &[i64]) {
        let listed: HashSet<i64> = order.iter().copied().collect();
        self.selected.retain(|id| listed.contains(id));
        if self.anchor.is_some_and(|id| !listed.contains(&id)) {
            self.anchor = None;
        }
        if self.focus.is_some_and(|id| !listed.contains(&id)) {
            self.focus = None;
        }
    }
}

/// The message to select after `removed` left the list, as Thunderbird and Apple Mail do: the
/// first remaining one after the focused (or last removed) row, else the nearest one before.
pub(crate) fn next_after_removal(
    order: &[i64],
    removed: &[i64],
    focus: Option<i64>,
) -> Option<i64> {
    let gone: HashSet<i64> = removed.iter().copied().collect();
    let position = |id: i64| order.iter().position(|known| *known == id);
    let from = focus
        .filter(|id| gone.contains(id))
        .and_then(position)
        .or_else(|| removed.iter().filter_map(|id| position(*id)).max())?;
    let remains = |id: &&i64| !gone.contains(*id);
    order[from..]
        .iter()
        .find(remains)
        .or_else(|| order[..from].iter().rev().find(remains))
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORDER: [i64; 6] = [10, 11, 12, 13, 14, 15];

    #[test]
    fn a_click_selects_one_and_cmd_click_toggles() {
        let mut selection = Selection::single(11);
        assert_eq!(selection.only(), Some(11));
        selection.toggle(13);
        assert_eq!(selection.in_order(&ORDER), [11, 13]);
        assert_eq!(selection.only(), None);
        selection.toggle(11);
        assert_eq!(selection.in_order(&ORDER), [13]);
        assert_eq!(selection.focus(), Some(11));
    }

    #[test]
    fn shift_click_selects_the_range_from_the_anchor_either_way() {
        let mut selection = Selection::single(12);
        selection.extend_to(&ORDER, 14);
        assert_eq!(selection.in_order(&ORDER), [12, 13, 14]);
        selection.extend_to(&ORDER, 10);
        assert_eq!(selection.in_order(&ORDER), [10, 11, 12]);
        assert_eq!(selection.focus(), Some(10));
        // Without an anchor in the list, a shift-click is a plain click.
        let mut fresh = Selection::default();
        fresh.extend_to(&ORDER, 13);
        assert_eq!(fresh.in_order(&ORDER), [13]);
    }

    #[test]
    fn j_and_k_move_and_shift_extends() {
        let mut selection = Selection::default();
        assert_eq!(selection.step(&ORDER, 1, false), Some(10));
        assert_eq!(selection.step(&ORDER, 1, true), Some(11));
        assert_eq!(selection.step(&ORDER, 1, true), Some(12));
        assert_eq!(selection.in_order(&ORDER), [10, 11, 12]);
        assert_eq!(selection.step(&ORDER, -1, true), Some(11));
        assert_eq!(selection.in_order(&ORDER), [10, 11]);
        assert_eq!(selection.step(&ORDER, 1, false), Some(12));
        assert_eq!(selection.in_order(&ORDER), [12]);
        let mut first = Selection::single(10);
        assert_eq!(
            first.step(&ORDER, -1, false),
            None,
            "no row above the first"
        );
        let mut last = Selection::single(15);
        assert_eq!(last.step(&ORDER, 1, true), None, "no row below the last");
    }

    #[test]
    fn ids_that_left_the_list_are_never_acted_on() {
        let mut selection = Selection::single(12);
        selection.toggle(99);
        assert_eq!(selection.in_order(&ORDER), [12]);
    }

    #[test]
    fn clearing_keeps_the_keyboard_row() {
        let mut selection = Selection::single(11);
        selection.extend_to(&ORDER, 13);
        selection.clear();
        assert_eq!(selection.len(), 0);
        assert_eq!(selection.focus(), Some(13));
        assert_eq!(selection.step(&ORDER, 1, false), Some(14));
    }

    #[test]
    fn select_all_and_reload_keep_what_is_listed() {
        let mut selection = Selection::single(12);
        selection.select_all(&ORDER);
        assert_eq!(selection.len(), 6);
        assert_eq!(selection.focus(), Some(12));
        selection.keep_listed(&[10, 11, 15]);
        assert_eq!(selection.in_order(&ORDER), [10, 11, 15]);
        assert_eq!(selection.focus(), None);
    }

    #[test]
    fn after_removal_the_next_message_is_selected() {
        assert_eq!(next_after_removal(&ORDER, &[12], Some(12)), Some(13));
        assert_eq!(
            next_after_removal(&ORDER, &[11, 12, 13], Some(11)),
            Some(14)
        );
        // A range removed: after its last row, whatever the focus.
        assert_eq!(next_after_removal(&ORDER, &[12, 13], None), Some(14));
    }

    #[test]
    fn at_the_end_of_the_list_the_previous_message_is_selected() {
        assert_eq!(next_after_removal(&ORDER, &[15], Some(15)), Some(14));
        assert_eq!(
            next_after_removal(&ORDER, &[13, 14, 15], Some(15)),
            Some(12)
        );
        assert_eq!(next_after_removal(&ORDER, &ORDER, Some(10)), None);
        assert_eq!(next_after_removal(&[], &[1], Some(1)), None);
    }
}
