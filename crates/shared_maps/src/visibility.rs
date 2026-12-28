//! Per-installation choices. These live beside the replica in the local vault,
//! never in an MLS payload, a Loro update or a snapshot sent on admission.
use crate::document::{Contents, Item, Place};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

// The first two postcard tags are exactly the old false/true bytes. Keep that
// order so existing maps (including pending offline edits) open unchanged.
#[derive(Serialize, Deserialize)]
pub(crate) enum Visibility {
    Hidden,
    Shown,
    Custom(BTreeMap<Option<String>, Picks>),
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Picks {
    // Like Saved, a list remembers its own switch when it becomes empty.
    empty: bool,
    // A POI can be selected independently in several lists.
    places: BTreeSet<String>,
}

type States<'a> = HashMap<Option<&'a str>, Option<bool>>;

impl Visibility {
    pub fn is_custom(&self) -> bool {
        matches!(self, Self::Custom(_))
    }

    fn empty(&self, id: &Option<String>) -> bool {
        match self {
            Self::Hidden => false,
            Self::Shown => true,
            Self::Custom(by_list) => by_list.get(id).is_some_and(|p| p.empty),
        }
    }

    pub fn shown(&self, item: &Item<Place>) -> bool {
        match self {
            Self::Hidden => false,
            Self::Shown => true,
            Self::Custom(by_list) => by_list
                .get(&item.list)
                .is_some_and(|p| p.places.contains(&item.value.id)),
        }
    }

    // Combine children bottom-up. None as a key is the map itself. None as
    // a value is a partially selected folder. Redacted places don't count.
    pub fn states<'a>(&self, doc: &'a Contents, blocked: &BTreeSet<String>) -> States<'a> {
        fn add<'a>(states: &mut States<'a>, id: Option<&'a str>, state: Option<bool>) {
            states
                .entry(id)
                .and_modify(|old| {
                    if *old != state {
                        *old = None;
                    }
                })
                .or_insert(state);
        }
        let mut states = States::new();
        for item in &doc.places {
            if !blocked.contains(&item.author) {
                add(&mut states, item.list.as_deref(), Some(self.shown(item)));
            }
        }
        for list in doc.lists.iter().rev() {
            let state = *states
                .entry(Some(list.id.as_str()))
                .or_insert_with(|| Some(self.empty(&Some(list.id.clone()))));
            add(&mut states, list.parent.as_deref(), state);
        }
        states
            .entry(None)
            .or_insert_with(|| Some(self.empty(&None)));
        states
    }

    pub fn set(
        &mut self,
        doc: &Contents,
        list: Option<&str>,
        place: Option<&str>,
        show: bool,
    ) -> Result<()> {
        if list.is_none() && place.is_none() {
            *self = if show { Self::Shown } else { Self::Hidden };
            return Ok(());
        }
        ensure!(
            list.is_none_or(|id| doc.lists.iter().any(|l| l.id == id)),
            "unknown list"
        );
        let mut subtree = HashSet::new();
        if let Some(id) = place {
            ensure!(
                doc.places
                    .iter()
                    .any(|p| p.list.as_deref() == list && p.value.id == id),
                "unknown place"
            );
        } else {
            subtree.insert(list);
            for child in &doc.lists {
                if subtree.contains(&child.parent.as_deref()) {
                    subtree.insert(Some(child.id.as_str()));
                }
            }
        }
        *self = Self::custom(
            doc,
            |id| {
                if subtree.contains(&id.as_deref()) {
                    show
                } else {
                    self.empty(id)
                }
            },
            |p| {
                if subtree.contains(&p.list.as_deref())
                    || (p.list.as_deref() == list && place == Some(p.value.id.as_str()))
                {
                    show
                } else {
                    self.shown(p)
                }
            },
        );
        Ok(())
    }

    // Use the previous tree's state for new children, before those children
    // can affect it. A move into an all-on list turns on the whole subtree.
    // Other moves keep their selections. Editing a note never toggles a copy.
    pub fn follow(&mut self, before: &Contents, after: &Contents, blocked: &BTreeSet<String>) {
        if !self.is_custom() {
            return;
        }
        let states = self.states(before, blocked);
        let all_on = |id: Option<&str>| states.get(&id) == Some(&Some(true));
        let parents: HashMap<_, _> = before
            .lists
            .iter()
            .map(|l| (&l.id, l.parent.as_deref()))
            .collect();
        let mut turn_on = HashSet::new();
        // Lists are in parent-first order, even after concurrent moves.
        for list in &after.lists {
            if turn_on.contains(&list.parent.as_deref())
                || (parents.get(&list.id) != Some(&list.parent.as_deref())
                    && all_on(list.parent.as_deref()))
            {
                turn_on.insert(Some(list.id.as_str()));
            }
        }
        let mut previous = HashSet::new();
        let mut selected = HashSet::new();
        for item in &before.places {
            previous.insert((&item.list, &item.value.id));
            // Relocation keeps the last edit's operation ID, even for bulk adds.
            if self.shown(item) {
                selected.insert((&item.op, &item.value.id));
            }
        }
        *self = Self::custom(
            after,
            |id| turn_on.contains(&id.as_deref()) || self.empty(id),
            |p| {
                turn_on.contains(&p.list.as_deref())
                    || self.shown(p)
                    || (!previous.contains(&(&p.list, &p.value.id))
                        && (all_on(p.list.as_deref()) || selected.contains(&(&p.op, &p.value.id))))
            },
        );
    }

    // Rebuild from live IDs only, dropping any deleted copies and lists.
    fn custom(
        doc: &Contents,
        empty: impl Fn(&Option<String>) -> bool,
        shown: impl Fn(&Item<Place>) -> bool,
    ) -> Self {
        let mut choices = BTreeMap::<_, Picks>::new();
        for id in std::iter::once(None).chain(doc.lists.iter().map(|l| Some(l.id.clone()))) {
            if empty(&id) {
                choices.entry(id).or_default().empty = true;
            }
        }
        for item in &doc.places {
            if shown(item) {
                choices
                    .entry(item.list.clone())
                    .or_default()
                    .places
                    .insert(item.value.id.clone());
            }
        }
        Self::Custom(choices)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lists::SharedList;

    #[test]
    fn old_switches_keep_their_postcard_slot() -> Result<()> {
        for on in [false, true] {
            let old = postcard::to_allocvec(&(on, true))?;
            let (visibility, discarded): (Visibility, bool) = postcard::from_bytes(&old)?;
            assert!(discarded);
            assert_eq!(visibility.empty(&None), on);
            assert!(!visibility.is_custom());
            assert_eq!(postcard::to_allocvec(&(visibility, discarded))?, old);
        }
        Ok(())
    }

    fn list(id: &str, parent: Option<&str>) -> SharedList {
        SharedList {
            id: id.into(),
            parent: parent.map(str::to_owned),
            title: Item::new(id.to_owned(), "me", id),
        }
    }

    fn place(id: &str, list: Option<&str>) -> Item<Place> {
        let mut item = Item::new(
            Place {
                id: id.into(),
                lat: 1.,
                lon: 2.,
                name: id.into(),
                note: String::new(),
                emoji: String::new(),
            },
            "me",
            &format!("{list:?}-{id}"),
        );
        item.list = list.map(str::to_owned);
        item
    }

    fn tree() -> Contents {
        Contents {
            title: Item::new("Walks".into(), "me", "start"),
            lists: vec![list("A", None), list("B", Some("A")), list("C", None)],
            places: vec![
                place("Park", Some("A")),
                place("Park", Some("B")),
                place("Pier", Some("B")),
            ],
        }
    }

    #[test]
    fn partial_selections_ignore_blocked_copies_and_cascade_to_empty_lists() -> Result<()> {
        let mut doc = tree();
        doc.places[2].author = "other".into();
        let mut v = Visibility::Hidden;
        v.set(&doc, Some("B"), Some("Park"), true)?;
        assert!(!v.shown(&doc.places[0]));
        assert!(v.shown(&doc.places[1]));
        let states = v.states(&doc, &BTreeSet::new());
        assert_eq!(states[&None], None);
        assert_eq!(states[&Some("A")], None);
        assert_eq!(states[&Some("B")], None);
        assert_eq!(states[&Some("C")], Some(false));
        let blocked = BTreeSet::from(["other".to_owned()]);
        assert_eq!(v.states(&doc, &blocked)[&Some("B")], Some(true));
        let mut next = doc.clone();
        next.places.push(place("Path", Some("B")));
        v.follow(&doc, &next, &blocked);
        assert!(v.shown(&next.places[3]));
        v.set(&next, Some("A"), None, true)?;
        assert!(next.places.iter().all(|p| v.shown(p)));
        assert_eq!(v.states(&next, &blocked)[&None], None);
        v.set(&next, Some("C"), None, true)?;
        assert_eq!(v.states(&next, &blocked)[&None], Some(true));
        v.set(&next, Some("A"), None, false)?;
        assert!(next.places.iter().all(|p| !v.shown(p)));
        assert!(v.set(&next, Some("missing"), None, true).is_err());
        assert!(v.set(&next, Some("C"), Some("Park"), true).is_err());
        Ok(())
    }

    #[test]
    fn moves_to_an_on_branch_turn_on_descendants_and_other_moves_preserve_picks() -> Result<()> {
        let before = tree();
        let mut v = Visibility::Hidden;
        let blocked = BTreeSet::new();
        v.set(&before, Some("C"), None, true)?;
        let mut moved = before.clone();
        moved.lists[0].parent = Some("C".into());
        moved.lists.rotate_right(1);
        v.follow(&before, &moved, &blocked);
        assert!(moved.places.iter().all(|p| v.shown(p)));
        v.set(&moved, Some("B"), Some("Pier"), false)?;
        v.follow(&moved, &before, &blocked);
        assert!(v.shown(&before.places[1]));
        assert!(!v.shown(&before.places[2]));
        let mut after = before.clone();
        after.places[1].list = None;
        v.follow(&before, &after, &blocked);
        assert!(v.shown(&after.places[1]));
        let mut removed = after.clone();
        removed.places.remove(1);
        v.follow(&after, &removed, &blocked);
        v.follow(&removed, &after, &blocked);
        assert!(
            !v.shown(&after.places[1]),
            "a new copy in a mixed map starts off"
        );
        Ok(())
    }
}
