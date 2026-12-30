//! The bound of a long list (ADR-035, decision 8): the option `--limit` of a list command and
//! the argument `limit` of its tool take the same items, so that the two agree.

use std::num::NonZeroUsize;

/// Which end of a list a bound keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keep {
    /// The first items: for a list sorted by name (`branch`, `tag`, `worktree list`,
    /// `remote list`), whose first item may be a detached HEAD or the main worktree.
    First,
    /// The last items, in their order: for a list in the order of its entries (`pr list`,
    /// `check list`), so that the newest item is never cut off.
    Last,
}

/// The items that a bound keeps, and whether it left any out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bounded<T> {
    /// The items kept, in the order of the list.
    pub items: Vec<T>,
    /// Whether the list held more items than the bound.
    pub truncated: bool,
}

impl<T> Bounded<T> {
    /// The bound with `f` applied to each kept item, in their order: work done per item, such
    /// as a recount, is done only for the items that the bound keeps.
    #[must_use]
    pub fn map<U>(self, f: impl FnMut(T) -> U) -> Bounded<U> {
        Bounded {
            items: self.items.into_iter().map(f).collect(),
            truncated: self.truncated,
        }
    }
}

/// At most `limit` items of `items` from the end that `keep` names; all of them without a
/// limit.
#[must_use]
pub fn bound<T>(mut items: Vec<T>, limit: Option<NonZeroUsize>, keep: Keep) -> Bounded<T> {
    let Some(limit) = limit.map(NonZeroUsize::get) else {
        return Bounded {
            items,
            truncated: false,
        };
    };
    let truncated = items.len() > limit;
    if truncated {
        match keep {
            Keep::First => items.truncate(limit),
            Keep::Last => {
                items.drain(..items.len() - limit);
            }
        }
    }
    Bounded { items, truncated }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bound_keeps_the_end_that_it_names() {
        let limit = NonZeroUsize::new(2);
        assert_eq!(
            bound(vec![1, 2, 3], limit, Keep::First),
            Bounded {
                items: vec![1, 2],
                truncated: true
            }
        );
        assert_eq!(
            bound(vec![1, 2, 3], limit, Keep::Last),
            Bounded {
                items: vec![2, 3],
                truncated: true
            }
        );
        assert_eq!(
            bound(vec![1, 2], limit, Keep::Last),
            Bounded {
                items: vec![1, 2],
                truncated: false
            }
        );
        assert_eq!(
            bound(vec![1, 2, 3], None, Keep::First),
            Bounded {
                items: vec![1, 2, 3],
                truncated: false
            }
        );
    }

    #[test]
    fn a_map_runs_only_on_the_kept_items() {
        let mut calls = 0;
        let mapped = bound(vec![1, 2, 3, 4, 5], NonZeroUsize::new(2), Keep::Last).map(|item| {
            calls += 1;
            item * 10
        });
        assert_eq!(calls, 2);
        assert_eq!(
            mapped,
            Bounded {
                items: vec![40, 50],
                truncated: true
            }
        );
    }
}
