//! Loro owns the editable data only. Each list element is a single versioned
//! item so the winning value and its most recent editor always travel together.
//! Concurrent edits to different items and moves merge independently.
use crate::{
    lists::{ListEdit, Lists, SharedList},
    valid_hex,
    wire::MAX_BYTES,
};
use anyhow::{Context, Result, bail, ensure};
use loro::{EncodedBlobMode, ExportMode, LoroDoc, LoroValue, ValueOrContainer};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::HashSet;

pub(crate) const LIMIT: usize = 2000;
// Leave space for the Loro snapshot encoding, authenticated policy and MLS
// envelope. Bound the live items, not the history discarded at admission.
const MAX_PLACE_BYTES: usize = MAX_BYTES / 2;

pub fn valid_text(s: &str, max: usize, multiline: bool) -> bool {
    s.len() <= max && !s.chars().any(|ch| {
        (ch.is_control() && !(multiline && ch == '\n')) ||
            matches!(ch,'\u{061c}' | '\u{200e}'|'\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
    })
}

pub fn valid_name(s: &str) -> bool {
    !s.trim().is_empty() && valid_text(s, 512, false)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Place {
    pub id: String,
    pub lat: f64,
    pub lon: f64,
    pub name: String,
    pub note: String,
    pub emoji: String,
}

impl Place {
    fn validate(&self) -> Result<()> {
        ensure!(
            valid_name(&self.name)
                && valid_text(&self.note, 4096, true)
                && valid_text(&self.emoji, 64, false)
        );
        ensure!(!self.id.is_empty() && valid_text(&self.id, 192, false));
        ensure!(self.lon.abs() <= 180. && self.lat.abs() <= 90.);
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Item<T> {
    pub value: T,
    pub author: String,
    pub op: String,
    // Part of the JSON element in Loro. Missing on pre-list maps and on
    // titles. Keep Place's postcard layout intact for pending edits/drafts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list: Option<String>,
}

impl<T> Item<T> {
    pub fn new(value: T, author: &str, op: &str) -> Self {
        Self {
            value,
            author: author.to_owned(),
            op: op.to_owned(),
            list: None,
        }
    }

    fn matches(&self, author: &str, op: &str) -> bool {
        self.author == author && self.op == op
    }

    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(self.list.as_deref().is_none_or(|id| valid_hex(id, 32)));
        ensure!(valid_hex(&self.author, 64) && valid_hex(&self.op, 32));
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Contents {
    pub title: Item<String>,
    pub places: Vec<Item<Place>>,
    pub lists: Vec<SharedList>,
}

// Concurrent inserts of one POI can produce multiple elements. Show and
// count just the first per live list, while edits address all observed copies.
fn visible(lists: &[SharedList]) -> impl FnMut(&Item<Place>) -> bool + '_ {
    let live: HashSet<_> = lists.iter().map(|list| &list.id).collect();
    let mut seen = HashSet::new();
    move |p| {
        p.list.as_ref().is_none_or(|id| live.contains(id))
            && seen.insert((p.list.clone(), p.value.id.clone()))
    }
}

impl Contents {
    pub fn projected(mut self) -> Self {
        self.places.retain(visible(&self.lists));
        self
    }
}

/// Reuse the contents already read during validation when updating local layers.
pub struct Change {
    pub before: Contents,
    pub after: Contents,
}

#[derive(Clone, Serialize, Deserialize)]
pub enum Edit {
    Rename(String),
    Add(Place),
    Update(Place),
    Delete(String),
    Move { id: String, before: Option<String> },
    AddMany(Vec<Place>),
    // Append variants so existing offline jobs keep their postcard tags.
    InList(String, Box<Edit>),
    Lists(ListEdit),
    Relocate { id: String, to: Option<String> },
}

impl Edit {
    pub fn in_list(self, list: Option<String>) -> Self {
        match list {
            None => self,
            Some(id) => Self::InList(id, Box::new(self)),
        }
    }

    pub fn scoped(&self) -> (Option<&str>, &Self) {
        match self {
            Self::InList(id, edit) => (Some(id), edit),
            _ => (None, self),
        }
    }

    /// The destination must still exist when publishing offline work.
    /// A move *out* of a concurrently deleted subtree can still succeed.
    pub fn destination(&self) -> Option<&str> {
        let (parent, edit) = self.scoped();
        match edit {
            Self::Add(_) | Self::AddMany(_) => parent,
            Self::Relocate { to, .. } => to.as_deref(),
            Self::Lists(ListEdit::Create { parent, .. } | ListEdit::Move { parent, .. }) => {
                parent.as_deref()
            }
            _ => None,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Document(Vec<u8>);

pub(crate) fn decode<T: DeserializeOwned>(value: LoroValue) -> Result<T> {
    let LoroValue::String(s) = value else {
        bail!("unexpected map data")
    };
    Ok(serde_json::from_str(&s)?)
}

fn items(doc: &LoroDoc, lists: &[SharedList]) -> Result<Vec<Item<Place>>> {
    let list = doc.get_movable_list("places");
    let mut active = visible(lists);
    let mut count = 0;
    let mut bytes = 0;
    list.to_vec()
        .into_iter()
        .map(|value| {
            let LoroValue::String(text) = value else {
                bail!("unexpected place data")
            };
            let place = serde_json::from_str(&text)?;
            if active(&place) {
                count += 1;
                bytes += text.len();
                ensure!(count <= LIMIT && bytes <= MAX_PLACE_BYTES, "map full");
            }
            Ok(place)
        })
        .collect()
}

fn read(doc: &LoroDoc) -> Result<Contents> {
    let Some(ValueOrContainer::Value(value)) = doc.get_map("map").get("title") else {
        bail!("missing title")
    };
    let title: Item<String> = decode(value)?;
    title.validate()?;
    ensure!(title.list.is_none() && valid_name(&title.value));
    let lists = Lists::read(doc)?.ordered;
    let places = items(doc, &lists)?;
    for item in &places {
        item.validate()?;
        item.value.validate()?;
    }
    Ok(Contents {
        title,
        places,
        lists,
    })
}

impl Document {
    /// Build a new generation on admission, never a full history snapshot
    /// of the previous document. A shallow export alone can retain edits.
    pub fn fresh(contents: &Contents) -> Result<Self> {
        let doc = LoroDoc::new();
        doc.get_map("map")
            .insert("title", serde_json::to_string(&contents.title)?)?;
        Lists::rebuild(&doc, &contents.lists)?;
        let list = doc.get_movable_list("places");
        let mut active = visible(&contents.lists);
        for place in &contents.places {
            if active(place) {
                list.push(serde_json::to_string(place)?)?;
            }
        }
        read(&doc)?;
        Ok(Self(doc.export(ExportMode::Snapshot)?))
    }

    pub fn contents(&self) -> Result<Contents> {
        Ok(read(&LoroDoc::from_snapshot(&self.0)?)?.projected())
    }

    pub fn edit(&mut self, edit: &Edit, author: &str, op: &str) -> Result<Option<Vec<u8>>> {
        let doc = LoroDoc::from_snapshot(&self.0)?;
        let from = doc.oplog_vv();
        let list = doc.get_movable_list("places");
        let (parent, edit) = edit.scoped();
        let mut lists = Lists::read(&doc)?;
        let places = items(&doc, &lists.ordered)?;
        lists.check_parent(parent)?;
        let item = |place: &Place| -> Result<String> {
            let mut item = Item::new(place, author, op);
            item.list = parent.map(str::to_owned);
            Ok(serde_json::to_string(&item)?)
        };
        let indices = |id: &str| -> Vec<usize> {
            places
                .iter()
                .enumerate()
                .filter(|(_, p)| p.value.id == id && p.list.as_deref() == parent)
                .map(|(i, _)| i)
                .collect()
        };
        let add = |additions: &[Place]| -> Result<()> {
            ensure!(additions.len() <= LIMIT, "map full");
            let mut known: HashSet<_> = places
                .iter()
                .filter(|p| p.list.as_deref() == parent)
                .map(|p| &p.value.id)
                .collect();
            for place in additions {
                if !known.insert(&place.id) {
                    continue;
                }
                place.validate()?;
                list.push(item(place)?)?;
            }
            Ok(())
        };
        match edit {
            Edit::Rename(name) => {
                ensure!(valid_name(name));
                doc.get_map("map").insert(
                    "title",
                    serde_json::to_string(&Item::new(name, author, op))?,
                )?;
            }
            Edit::Add(place) => add(std::slice::from_ref(place))?,
            Edit::AddMany(places) => add(places)?,
            Edit::Update(place) => {
                place.validate()?;
                let text = item(place)?;
                for i in indices(&place.id) {
                    list.set(i, text.clone())?;
                }
            }
            Edit::InList(..) => bail!("unexpected nested edit"),
            Edit::Lists(change) => {
                // Loro may move a child out of a concurrently deleted
                // subtree. Let tree visibility hide its places together
                // with the child. A separate delete would lose the notes
                // even if the move wins. Admission drops hidden history.
                lists.edit(&doc, change, author, op)?;
            }
            Edit::Relocate { id, to } => {
                lists.check_parent(to.as_deref())?;
                ensure!(
                    !places.iter().any(|p| p.list == *to && p.value.id == *id),
                    "duplicate place"
                );
                let copies = indices(id);
                let Some((&first, rest)) = copies.split_first() else {
                    return Ok(None);
                };
                let mut moved = places[first].clone();
                moved.list = to.clone();
                list.set(first, serde_json::to_string(&moved)?)?;
                for &index in rest.iter().rev() {
                    list.delete(index, 1)?;
                }
            }
            Edit::Delete(id) => {
                for i in indices(id).into_iter().rev() {
                    list.delete(i, 1)?;
                }
            }
            Edit::Move { id, before } => {
                let copies = indices(id);
                let Some((&i, duplicates)) = copies.split_first() else {
                    return Ok(None);
                };
                let mut j = before
                    .as_deref()
                    .and_then(|x| indices(x).first().copied())
                    .unwrap_or(places.len());
                // Keep the exact element (including its author) shown in
                // contents(). Otherwise moving it past a hidden copy could
                // bring back someone else's value at the previous position.
                for &k in duplicates.iter().rev() {
                    list.delete(k, 1)?;
                    if k < j {
                        j -= 1;
                    }
                }
                if i < j {
                    j -= 1;
                }
                if i != j {
                    list.mov(i, j)?;
                }
            }
        }
        doc.commit();
        if from == doc.oplog_vv() {
            return Ok(None);
        }
        if matches!(
            edit,
            Edit::Add(_) | Edit::AddMany(_) | Edit::Update(_) | Edit::Relocate { .. }
        ) {
            items(&doc, &lists.ordered)?;
        }
        let delta = doc.export(ExportMode::updates(&from))?;
        self.0 = doc.export(ExportMode::Snapshot)?;
        Ok(Some(delta))
    }

    /// Only called for an authenticated admin. Import in isolation so a
    /// malformed or incomplete delta cannot leave a half-applied document.
    pub fn apply(&mut self, delta: &[u8], author: &str, op: &str) -> Result<Change> {
        self.merge(delta, author, op, None)
    }

    pub fn merge(
        &mut self,
        delta: &[u8],
        author: &str,
        op: &str,
        destination: Option<&str>,
    ) -> Result<Change> {
        let meta = LoroDoc::decode_import_blob_meta(delta, true)?;
        ensure!(meta.mode == EncodedBlobMode::Updates && meta.change_num <= 32);
        let doc = LoroDoc::from_snapshot(&self.0)?;
        let old = read(&doc)?;
        if let Some(id) = destination {
            ensure!(
                old.lists.iter().any(|list| list.id == id),
                "deleted destination"
            );
        }
        let titles = Lists::titles(&doc)?;
        // An element keeps its ID through a reorder or a move between lists.
        // A separate copy of the same POI must carry its own edit, even if
        // every byte of the note was copied. Check hidden elements too.
        let places = doc.get_movable_list("places");
        let prior: std::collections::HashMap<_, _> =
            places.get_elem_ids().into_iter().zip(&old.places).collect();
        ensure!(doc.import(delta)?.pending.is_none(), "missing dependencies");
        let new = read(&doc)?;
        ensure!(new.title == old.title || new.title.matches(author, op));
        for (node, (id, title)) in Lists::titles(&doc)? {
            if let Some((previous_id, previous)) = titles.get(&node) {
                ensure!(previous_id == &id && (*previous == title || title.matches(author, op)));
            } else {
                ensure!(id == op && title.matches(author, op));
            }
        }
        let ids = places.get_elem_ids();
        ensure!(ids.len() == new.places.len());
        for (id, item) in ids.into_iter().zip(&new.places) {
            ensure!(
                item.matches(author, op)
                    || prior.get(&id).is_some_and(|previous| {
                        previous.matches(&item.author, &item.op) && previous.value == item.value
                    }),
                "incorrect item author"
            );
        }
        self.0 = doc
            .export(ExportMode::Snapshot)
            .context("cannot save map")?;
        Ok(Change {
            before: old,
            after: new,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn place(id: &str) -> Place {
        Place {
            id: id.into(),
            name: id.into(),
            lat: 1.0,
            lon: -2.1,
            note: String::new(),
            emoji: String::new(),
        }
    }

    fn create_list(parent: Option<&str>, name: &str) -> Edit {
        Edit::Lists(ListEdit::Create {
            parent: parent.map(str::to_owned),
            name: name.into(),
        })
    }

    #[test]
    fn only_a_move_can_keep_another_editors_attribution() -> Result<()> {
        let alice = "a".repeat(64);
        let bob = "b".repeat(64);
        let list = "1".repeat(32);
        let original = "2".repeat(32);
        let op = "3".repeat(32);
        let mut cafe = place("cafe");
        cafe.note = "Outside tables".into();
        let mut receiver = Document::fresh(&Contents {
            title: Item::new("Lunch".into(), &alice, &"0".repeat(32)),
            places: vec![Item::new(cafe.clone(), &alice, &original)],
            lists: vec![],
        })?;
        receiver.edit(&create_list(None, "Tea"), &bob, &list)?;
        let before = receiver.contents()?;
        let mut sender = receiver.clone();
        let copy = Edit::Add(cafe).in_list(Some(list.clone()));
        let duplicate = sender.edit(&copy, &alice, &original)?.unwrap();
        assert!(receiver.apply(&duplicate, &bob, &op).is_err());
        assert_eq!(receiver.contents()?, before);

        let mut sender = receiver.clone();
        let relocate = Edit::Relocate {
            id: "cafe".into(),
            to: Some(list.clone()),
        };
        let moved = sender.edit(&relocate, &bob, &op)?.unwrap();
        receiver.apply(&moved, &bob, &op)?;
        let after = receiver.contents()?;
        assert_eq!(after.places.len(), 1);
        assert_eq!(after.places[0].list.as_ref(), Some(&list));
        assert!(after.places[0].matches(&alice, &original));
        Ok(())
    }

    #[test]
    fn nested_copies_merge_without_sharing_notes_and_survive_fresh_snapshots() -> Result<()> {
        let alice = "a".repeat(64);
        let bob = "b".repeat(64);
        let food = "1".repeat(32);
        let cafes = "2".repeat(32);
        let mut a = Document::fresh(&Contents {
            title: Item::new("Weekend".into(), &alice, &"0".repeat(32)),
            places: vec![],
            lists: vec![],
        })?;
        let mut b = a.clone();
        let add = Edit::Add(place("poi:12"));
        for (edit, op) in [
            (create_list(None, "Food"), food.clone()),
            (create_list(Some(&food), "Cafés"), cafes.clone()),
            (create_list(None, "Parks"), "3".repeat(32)),
            (add.clone(), "4".repeat(32)),
            (add.clone().in_list(Some(food.clone())), "5".repeat(32)),
            (add.clone().in_list(Some(cafes.clone())), "6".repeat(32)),
        ] {
            let delta = a.edit(&edit, &alice, &op)?.unwrap();
            b.apply(&delta, &alice, &op)?;
            assert_eq!(a.contents()?, b.contents()?);
        }
        assert!(
            a.edit(&add.in_list(Some(food.clone())), &alice, &"7".repeat(32))?
                .is_none()
        );
        let change = |note: &str, list: &String| {
            let mut p = place("poi:12");
            p.note = note.into();
            Edit::Update(p).in_list(Some(list.clone()))
        };
        let left = a
            .edit(&change("Breakfast", &food), &alice, &"8".repeat(32))?
            .unwrap();
        let right = b
            .edit(&change("Espresso", &cafes), &bob, &"9".repeat(32))?
            .unwrap();
        a.apply(&right, &bob, &"9".repeat(32))?;
        b.apply(&left, &alice, &"8".repeat(32))?;
        let snapshot = b.contents()?;
        assert_eq!(a.contents()?, snapshot);
        assert_eq!(snapshot.places.len(), 3);
        assert_eq!(snapshot.places[0].value.note, "");
        assert_eq!(snapshot.places[1].value.note, "Breakfast");
        assert_eq!(snapshot.places[2].value.note, "Espresso");
        assert_eq!(snapshot.places[2].author, bob);
        assert_eq!(snapshot.lists[1].parent.as_ref(), Some(&food));
        let mut fresh = Document::fresh(&snapshot)?;
        assert_eq!(fresh.contents()?, snapshot);
        let rename = Edit::Lists(ListEdit::Rename {
            id: cafes.clone(),
            name: "Drinks".into(),
        });
        let mut receiver = fresh.clone();
        let delta = fresh.edit(&rename, &bob, &"a".repeat(32))?.unwrap();
        assert!(receiver.apply(&delta, &alice, &"a".repeat(32)).is_err());
        receiver.apply(&delta, &bob, &"a".repeat(32))?;
        assert_eq!(receiver.contents()?.lists[1].title.author, bob);
        let cycle = Edit::Lists(ListEdit::Move {
            id: food.clone(),
            parent: Some(cafes.clone()),
        });
        assert!(fresh.edit(&cycle, &bob, &"b".repeat(32)).is_err());
        let parks = "3".repeat(32);
        let move_place = Edit::Relocate {
            id: "poi:12".into(),
            to: Some(parks.clone()),
        }
        .in_list(Some(cafes.clone()));
        let delta = fresh.edit(&move_place, &alice, &"c".repeat(32))?.unwrap();
        receiver.apply(&delta, &alice, &"c".repeat(32))?;
        let delete = Edit::Lists(ListEdit::Delete { id: food.clone() });
        let delta = fresh.edit(&delete, &alice, &"d".repeat(32))?.unwrap();
        receiver.apply(&delta, &alice, &"d".repeat(32))?;
        let after = receiver.contents()?;
        assert_eq!(after.lists.len(), 1);
        assert_eq!(after.places.len(), 2);
        let moved = &after.places[1];
        assert_eq!(moved.list.as_ref(), Some(&parks));
        assert_eq!(moved.author, bob);
        assert_eq!(moved.value.note, "Espresso");
        assert_eq!(Document::fresh(&after)?.contents()?, after);
        Ok(())
    }

    #[test]
    fn moving_a_child_out_while_another_editor_deletes_its_parent_converges() -> Result<()> {
        let alice = "a".repeat(64);
        let bob = "b".repeat(64);
        let parent = "1".repeat(32);
        let child = "2".repeat(32);
        let mut a = Document::fresh(&Contents {
            title: Item::new("Weekend".into(), &alice, &"0".repeat(32)),
            places: vec![],
            lists: vec![],
        })?;
        a.edit(&create_list(None, "Food"), &alice, &parent)?;
        a.edit(&create_list(Some(&parent), "Tea"), &alice, &child)?;
        let mut tea = place("tea");
        tea.note = "Try the oolong".into();
        a.edit(
            &Edit::Add(tea.clone()).in_list(Some(child.clone())),
            &alice,
            &"5".repeat(32),
        )?;
        let mut b = a.clone();
        let left = a
            .edit(
                &Edit::Lists(ListEdit::Delete { id: parent }),
                &alice,
                &"3".repeat(32),
            )?
            .unwrap();
        let right = b
            .edit(
                &Edit::Lists(ListEdit::Move {
                    id: child.clone(),
                    parent: None,
                }),
                &bob,
                &"4".repeat(32),
            )?
            .unwrap();
        // A new member admitted while the entire subtree is gone gets
        // no places or hidden history in their fresh snapshot.
        let fresh = Document::fresh(&a.contents()?)?;
        assert!(fresh.contents()?.places.is_empty());
        assert_eq!(LoroDoc::from_snapshot(&fresh.0)?.len_ops(), 1);
        a.apply(&right, &bob, &"4".repeat(32))?;
        b.apply(&left, &alice, &"3".repeat(32))?;
        assert_eq!(a.contents()?, b.contents()?);
        let contents = a.contents()?;
        assert_eq!(contents.lists[0].id, child);
        assert_eq!(contents.places.len(), 1);
        assert_eq!(contents.places[0].value, tea);
        assert_eq!(contents.places[0].author, alice);
        Ok(())
    }

    #[test]
    fn a_concurrent_insert_into_a_deleted_list_does_not_fill_the_map() -> Result<()> {
        let alice = "a".repeat(64);
        let bob = "b".repeat(64);
        let list = "1".repeat(32);
        let mut a = Document::fresh(&Contents {
            title: Item::new("Weekend".into(), &alice, &"0".repeat(32)),
            places: vec![],
            lists: vec![],
        })?;
        a.edit(&create_list(None, "Food"), &alice, &list)?;
        let mut b = a.clone();
        a.edit(
            &Edit::Lists(ListEdit::Delete { id: list.clone() }),
            &alice,
            &"2".repeat(32),
        )?;
        let full =
            Edit::AddMany((0..LIMIT).map(|i| place(&i.to_string())).collect()).in_list(Some(list));
        let delta = b.edit(&full, &bob, &"3".repeat(32))?.unwrap();
        assert!(
            b.edit(&Edit::Add(place("overflow")), &bob, &"4".repeat(32))
                .is_err()
        );
        a.apply(&delta, &bob, &"3".repeat(32))?;
        assert!(a.contents()?.places.is_empty());
        a.edit(&Edit::Add(place("room")), &alice, &"5".repeat(32))?;
        assert_eq!(a.contents()?.places[0].value.id, "room");
        Ok(())
    }

    #[test]
    fn copying_a_list_is_atomic_and_each_place_keeps_its_own_author() -> Result<()> {
        let alice = "a".repeat(64);
        let bob = "b".repeat(64);
        let mut a = Document::fresh(&Contents {
            title: Item::new("Coffee".to_owned(), &alice, &"0".repeat(32)),
            places: vec![],
            lists: vec![],
        })?;
        let mut b = a.clone();
        let op = "1".repeat(32);
        let edit = Edit::AddMany(vec![place("one"), place("two"), place("one")]);
        let delta = a.edit(&edit, &alice, &op)?.unwrap();
        b.apply(&delta, &alice, &op)?;
        assert_eq!(a.contents()?, b.contents()?);
        assert!(a.edit(&edit, &alice, &op)?.is_none());
        let mut changed = place("two");
        changed.note = "Outside tables".to_owned();
        let op = "2".repeat(32);
        let delta = b.edit(&Edit::Update(changed), &bob, &op)?.unwrap();
        let before = a.contents()?;
        assert!(a.apply(&delta, &alice, &op).is_err());
        assert!(a.apply(&delta, &bob, &"3".repeat(32)).is_err());
        assert_eq!(a.contents()?, before);
        a.apply(&delta, &bob, &op)?;
        let items = a.contents()?.places;
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].author, alice);
        assert_eq!(items[1].author, bob);
        let edit = Edit::AddMany(vec![place("three"), place("")]);
        assert!(a.edit(&edit, &alice, &"3".repeat(32)).is_err());
        assert_eq!(a.contents()?, b.contents()?);
        Ok(())
    }

    #[test]
    fn moving_a_concurrent_duplicate_keeps_the_visible_place_and_its_author() -> Result<()> {
        let alice = "a".repeat(64);
        let bob = "b".repeat(64);
        let mut a = Document::fresh(&Contents {
            title: Item::new("Lunch".into(), &alice, &"0".repeat(32)),
            places: vec![],
            lists: vec![],
        })?;
        let mut b = a.clone();
        let left = a
            .edit(&Edit::Add(place("cafe")), &alice, &"1".repeat(32))?
            .unwrap();
        let mut other = place("cafe");
        other.note = "Outside seating".into();
        let right = b.edit(&Edit::Add(other), &bob, &"2".repeat(32))?.unwrap();
        b.apply(&left, &alice, &"1".repeat(32))?;
        a.apply(&right, &bob, &"2".repeat(32))?;
        let delta = a
            .edit(&Edit::Add(place("park")), &alice, &"3".repeat(32))?
            .unwrap();
        b.apply(&delta, &alice, &"3".repeat(32))?;
        let mut expected = a.contents()?;
        assert_eq!(expected, b.contents()?);
        assert_eq!(expected.places.len(), 2);
        expected.places.swap(0, 1);
        let delta = b
            .edit(
                &Edit::Move {
                    id: "cafe".into(),
                    before: None,
                },
                &bob,
                &"4".repeat(32),
            )?
            .unwrap();
        a.apply(&delta, &bob, &"4".repeat(32))?;
        assert_eq!(a.contents()?, expected);
        assert_eq!(b.contents()?, expected);
        Ok(())
    }

    #[test]
    fn offline_edits_merge_and_a_new_member_cannot_see_deleted_history() -> Result<()> {
        let alice = "a".repeat(64);
        let bob = "b".repeat(64);
        let op = "a".repeat(32);
        let mut a = Document::fresh(&Contents {
            title: Item::new("Bookshops".to_string(), &alice, &op),
            places: vec![],
            lists: vec![],
        })?;
        a.edit(&Edit::Add(place("deleted-secret")), &alice, &op)?;
        a.edit(&Edit::Delete("deleted-secret".into()), &alice, &op)?;
        let mut b = a.clone();
        let left = a
            .edit(&Edit::Add(place("first")), &alice, &"1".repeat(32))?
            .unwrap();
        let right = b
            .edit(&Edit::Add(place("second")), &bob, &"2".repeat(32))?
            .unwrap();
        assert!(a.apply(&right, &alice, &"2".repeat(32)).is_err());
        b.apply(&left, &alice, &"1".repeat(32))?;
        a.apply(&right, &bob, &"2".repeat(32))?;
        assert_eq!(a.contents()?, b.contents()?);
        assert_eq!(a.contents()?.places.len(), 2);
        let fresh = Document::fresh(&a.contents()?)?;
        assert_eq!(fresh.contents()?, a.contents()?);
        let doc = LoroDoc::from_snapshot(&fresh.0)?;
        assert_eq!(doc.len_ops(), 3);
        assert!(!fresh.0.windows(14).any(|w| w == b"deleted-secret"));
        Ok(())
    }
}
