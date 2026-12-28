//! Pure comment-thread logic (no GTK widgets): the child-reply tree shown in
//! the thread panel, its flattened row list and `ListStore` splices, the
//! like / dislike state transition and the relative timestamp.
//!
//! Ids: `bili_api::Reply::rpid` is `i64` while `root` / `parent` are `u64`.
//! The tree is keyed by `u64`; replies with a negative rpid (never seen in
//! practice) are skipped at the boundary.

use std::collections::{HashMap, HashSet};

use bili_api::{Reply, ReplyAction};
use gtk4::glib;

/// Deepest indented level; deeper replies are drawn at this level.
pub const MAX_VISUAL_LEVEL: u8 = 3;

/// Visual (indent) level of a reply at real `depth`: `1..=3`. Level 0 is
/// the root comment.
pub fn visual_level(depth: u8) -> u8 {
    depth.clamp(1, MAX_VISUAL_LEVEL)
}

/// A tree node without real content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placeholder {
    /// Deleted by the viewer; its children stay in place.
    Deleted,
    /// Parent of loaded replies that is itself not loaded (deleted,
    /// hidden, or never returned).
    Missing,
}

/// Stable identity of one visible row; a depth-3 node and its continuation
/// row share `rpid` and must stay distinct in diffs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RowId {
    Node(u64),
    More(u64),
}

/// One visible row of the flattened tree.
///
/// The connector fields describe the visible pre-order list at visual
/// level `v = row_level(row)` (`1..=3` for replies, `4` for a `more`
/// continuation row); the line of level `p` hangs under the level-`p`
/// avatar (level 0 = the root comment).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub rpid: u64,
    /// Relative depth from the active root (`1..=3` for replies, `4` for a
    /// `more` continuation row).
    pub depth: u8,
    /// Loaded descendants (all levels), including hidden ones.
    pub child_count: u32,
    pub collapsed: bool,
    /// `true` for the「继续深入」entry row under a depth-3 reply.
    pub more: bool,
    /// No later row at level `v` before the next row at a level `< v`: the
    /// parent line (level `v - 1`) ends at this row's elbow.
    pub last: bool,
    /// Bit `p` (for `p < v - 1`): the level-`p` line passes through this
    /// row, i.e. a later row at level `p + 1` comes before any row at a
    /// level `<= p`.
    pub rails: u8,
    /// The next visible row is at level `v + 1` (false when collapsed).
    pub has_kids: bool,
    /// Drawn as a placeholder (no avatar, body or actions) when set.
    pub placeholder: Option<Placeholder>,
}

impl Row {
    pub fn id(&self) -> RowId {
        if self.more {
            RowId::More(self.rpid)
        } else {
            RowId::Node(self.rpid)
        }
    }
}

/// Replace `remove` rows at `pos` with `add`, where the removed rows are
/// gone from the new list and the added ones are new to it (a splice never
/// removes a row that survives).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Splice {
    pub pos: u32,
    pub remove: u32,
    pub add: Vec<Row>,
}

/// How the row list changed. Apply `splices` first, one by one in the
/// given (strictly descending `pos`) order, then overwrite each `updates`
/// row at its position in the new list.
///
/// Rows that stay keep their item: a `ListView` keeps its scroll anchor and
/// focus item only while that item object stays in the model (GTK
/// `gtk_list_item_manager_model_items_changed_cb` re-guesses a removed
/// tracked item's position), so a surviving row whose fields changed must
/// be updated in place, never removed and re-added.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Edits {
    pub splices: Vec<Splice>,
    /// `(position in the new list, row)`, ascending; same rpid as before.
    pub updates: Vec<(u32, Row)>,
}

impl Edits {
    pub fn is_empty(&self) -> bool {
        self.splices.is_empty() && self.updates.is_empty()
    }
}

#[derive(Debug)]
struct Node {
    reply: Reply,
    /// `None` = attached directly to the root comment.
    parent: Option<u64>,
    children: Vec<u64>,
    depth: u8,
    descendants: u32,
    collapsed: bool,
    placeholder: Option<Placeholder>,
}

/// Child replies of one root comment, arranged by who replied to whom.
#[derive(Debug)]
pub struct ReplyTree {
    root: u64,
    focus: Option<u64>,
    nodes: HashMap<u64, Node>,
    top: Vec<u64>,
    /// `Missing` placeholder nodes (not counted as loaded replies).
    missing: usize,
}

impl ReplyTree {
    pub fn new(root_rpid: i64) -> Self {
        Self {
            root: u64::try_from(root_rpid).unwrap_or(0),
            focus: None,
            nodes: HashMap::new(),
            top: Vec::new(),
            missing: 0,
        }
    }

    #[cfg(test)]
    pub fn focus(&self) -> Option<u64> {
        self.focus
    }

    /// Focus on `rpid`'s subtree (`None` returns to the top-level root).
    /// Returns `false` if `Some(id)` is not in the tree.
    pub fn set_focus(&mut self, rpid: Option<u64>) -> bool {
        match rpid {
            None => {
                self.focus = None;
                true
            }
            Some(id) if self.nodes.contains_key(&id) => {
                self.focus = Some(id);
                true
            }
            Some(_) => false,
        }
    }

    pub fn descendant_count(&self, rpid: u64) -> u32 {
        self.nodes.get(&rpid).map_or(0, |n| n.descendants)
    }

    pub fn node_placeholder(&self, rpid: u64) -> Option<Placeholder> {
        self.nodes.get(&rpid).and_then(|n| n.placeholder)
    }

    /// Persist confirmed vote state on a loaded node so rebuilding views keeps it.
    pub fn set_vote(&mut self, rpid: u64, action: ReplyAction, like: u64) {
        if let Some(node) = self.nodes.get_mut(&rpid) {
            node.reply.action = action;
            node.reply.like = like;
        }
    }

    /// Sequence of focus roots needed to bring `rpid` within relative depth
    /// `<= MAX_VISUAL_LEVEL`, stepping every `MAX_VISUAL_LEVEL` ancestors from
    /// the top level. Returns `None` if `rpid` is not in the tree.
    pub fn focus_path_for(&self, rpid: u64) -> Option<Vec<u64>> {
        if !self.nodes.contains_key(&rpid) {
            return None;
        }
        let mut chain = Vec::new();
        let mut cur = Some(rpid);
        while let Some(id) = cur {
            chain.push(id);
            cur = self.nodes.get(&id).and_then(|n| n.parent);
        }
        chain.reverse();
        let step = usize::from(MAX_VISUAL_LEVEL);
        let mut base = 0;
        let mut path = Vec::new();
        while chain.len() - base > step {
            path.push(chain[base + step - 1]);
            base += step;
        }
        Some(path)
    }

    /// Loaded replies (visible or not), deleted ones included; `Missing`
    /// placeholders are not replies and do not count.
    pub fn len(&self) -> usize {
        self.nodes.len() - self.missing
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The node's reply; a placeholder has only its id fields.
    pub fn get(&self, rpid: u64) -> Option<&Reply> {
        self.nodes.get(&rpid).map(|n| &n.reply)
    }

    /// Add one page (time-ascending). A reply hangs under its `parent` when
    /// that is a loaded child reply (or a placeholder), at level 1 when the
    /// parent is the root (or 0, or itself), and otherwise under a
    /// `Missing` placeholder for that parent, created at level 1 when its
    /// first child arrives. A reply whose rpid is a `Missing` placeholder
    /// fills it in place. Other duplicates and the root itself are
    /// skipped. Siblings keep insertion order.
    pub fn insert_page(&mut self, items: Vec<Reply>) -> Edits {
        let before = self.rows();
        for reply in items {
            self.insert_one(reply);
        }
        diff(&before, &self.rows())
    }

    /// Add one reply the viewer just posted and expand every collapsed
    /// ancestor so its row is visible. Same attach rules as
    /// [`Self::insert_page`]; the edits only add rows (`remove == 0`) and
    /// update survivors in place.
    pub fn insert_shown(&mut self, reply: Reply) -> Edits {
        let before = self.rows();
        let rpid = u64::try_from(reply.rpid).ok();
        self.insert_one(reply);
        let mut up = rpid
            .and_then(|id| self.nodes.get(&id))
            .and_then(|n| n.parent);
        while let Some(id) = up {
            let node = self.nodes.get_mut(&id).expect("ancestor");
            node.collapsed = false;
            up = node.parent;
        }
        diff(&before, &self.rows())
    }

    fn insert_one(&mut self, reply: Reply) {
        let Ok(rpid) = u64::try_from(reply.rpid) else {
            return;
        };
        if rpid == self.root {
            return;
        }
        if let Some(node) = self.nodes.get_mut(&rpid) {
            // The late real parent replaces its placeholder where it is:
            // moving the subtree would reorder surviving rows, which only
            // remove + add could express.
            if node.placeholder == Some(Placeholder::Missing) {
                node.reply = reply;
                node.placeholder = None;
                self.missing -= 1;
            }
            return;
        }
        let p = reply.parent;
        let parent = if p == self.root || p == 0 || p == rpid {
            None
        } else {
            if !self.nodes.contains_key(&p) {
                self.add_missing(p, reply.root);
            }
            Some(p)
        };
        self.attach(rpid, reply, parent, None);
    }

    /// A level-1 `Missing` placeholder with id `rpid`.
    fn add_missing(&mut self, rpid: u64, root: u64) {
        let stub = Reply {
            rpid: i64::try_from(rpid).unwrap_or(0),
            root,
            ..Default::default()
        };
        self.missing += 1;
        self.attach(rpid, stub, None, Some(Placeholder::Missing));
    }

    fn attach(
        &mut self,
        rpid: u64,
        reply: Reply,
        parent: Option<u64>,
        placeholder: Option<Placeholder>,
    ) {
        let depth = match parent {
            Some(p) => self.nodes[&p].depth.saturating_add(1),
            None => 1,
        };
        match parent {
            Some(p) => self.nodes.get_mut(&p).expect("parent").children.push(rpid),
            None => self.top.push(rpid),
        }
        let mut up = parent;
        while let Some(id) = up {
            let node = self.nodes.get_mut(&id).expect("ancestor");
            node.descendants += 1;
            up = node.parent;
        }
        self.nodes.insert(
            rpid,
            Node {
                reply,
                parent,
                children: Vec::new(),
                depth,
                descendants: 0,
                collapsed: false,
                placeholder,
            },
        );
    }

    /// Turn a loaded reply into a `Deleted` placeholder in place; its
    /// children stay. Unknown rpid or already a placeholder → no change.
    pub fn mark_deleted(&mut self, rpid: u64) -> Edits {
        let before = self.rows();
        match self.nodes.get_mut(&rpid) {
            Some(node) if node.placeholder.is_none() => {
                node.placeholder = Some(Placeholder::Deleted);
                node.reply = Reply {
                    rpid: node.reply.rpid,
                    root: node.reply.root,
                    parent: node.reply.parent,
                    dialog: node.reply.dialog,
                    ..Default::default()
                };
            }
            _ => return Edits::default(),
        }
        diff(&before, &self.rows())
    }

    /// Flip collapsed / expanded. Unknown rpid → no change.
    pub fn toggle(&mut self, rpid: u64) -> Edits {
        let before = self.rows();
        match self.nodes.get_mut(&rpid) {
            Some(node) => node.collapsed = !node.collapsed,
            None => return Edits::default(),
        }
        diff(&before, &self.rows())
    }

    /// Pre-order flattening from the active root (`focus`, or top level);
    /// descendants of collapsed nodes are skipped, and relative depth
    /// `MAX_VISUAL_LEVEL` truncates into a `more` continuation row when it
    /// has loaded descendants.
    pub fn rows(&self) -> Vec<Row> {
        let mut out = Vec::with_capacity(self.nodes.len());
        let (base_depth, mut stack) = match self.focus.and_then(|id| self.nodes.get(&id)) {
            Some(root) => (
                root.depth,
                root.children.iter().rev().copied().collect::<Vec<_>>(),
            ),
            None => (0, self.top.iter().rev().copied().collect::<Vec<_>>()),
        };
        while let Some(id) = stack.pop() {
            let node = &self.nodes[&id];
            let rel_depth = node.depth.saturating_sub(base_depth).max(1);
            let at_cap = rel_depth >= MAX_VISUAL_LEVEL;
            out.push(Row {
                rpid: id,
                depth: rel_depth.min(MAX_VISUAL_LEVEL),
                child_count: node.descendants,
                collapsed: !at_cap && node.collapsed,
                more: false,
                last: false,
                rails: 0,
                has_kids: false,
                placeholder: node.placeholder,
            });
            if at_cap {
                if node.descendants > 0 {
                    out.push(Row {
                        rpid: id,
                        depth: MAX_VISUAL_LEVEL + 1,
                        child_count: node.descendants,
                        collapsed: false,
                        more: true,
                        last: false,
                        rails: 0,
                        has_kids: false,
                        placeholder: None,
                    });
                }
            } else if !node.collapsed {
                stack.extend(node.children.iter().rev().copied());
            }
        }
        connect(&mut out);
        out
    }

    /// Any visible row under the active root: the root draws its line.
    pub fn has_rows(&self) -> bool {
        match self.focus.and_then(|id| self.nodes.get(&id)) {
            Some(node) => !node.children.is_empty(),
            None => !self.top.is_empty(),
        }
    }

    /// Index of the reply row in `rows()` (`more` rows excluded); `None` if
    /// not loaded or hidden/truncated.
    pub fn position(&self, rpid: u64) -> Option<u32> {
        if !self.nodes.contains_key(&rpid) {
            return None;
        }
        self.rows()
            .iter()
            .position(|r| !r.more && r.rpid == rpid)
            .and_then(|i| u32::try_from(i).ok())
    }
}

fn row_level(row: &Row) -> u8 {
    if row.more {
        MAX_VISUAL_LEVEL + 1
    } else {
        visual_level(row.depth)
    }
}

/// Fill the connector fields of a pre-order row list in one backward pass.
/// `pending[l]`: a row at level `l` follows before any row at a level `< l`.
fn connect(rows: &mut [Row]) {
    let mut pending = [false; MAX_VISUAL_LEVEL as usize + 2];
    let mut next_level = 0u8; // 0 = no next row
    for row in rows.iter_mut().rev() {
        let v = row_level(row);
        let vi = usize::from(v);
        row.last = !pending[vi];
        row.rails = (0..v - 1)
            .filter(|&p| pending[usize::from(p) + 1])
            .fold(0, |m, p| m | 1 << p);
        row.has_kids = next_level == v + 1;
        pending[vi] = true;
        pending[vi + 1..].iter_mut().for_each(|x| *x = false);
        next_level = v;
    }
}

/// Edits turning `old` into `new` (both with distinct [`RowId`]s). Rows common
/// to both keep their relative order for tree inserts and toggles; they are
/// matched up and only updated. The rest become pure removals / insertions,
/// adjacent ones sharing a splice. If the common rows were reordered (never
/// for tree operations) the whole list is replaced instead.
fn diff(old: &[Row], new: &[Row]) -> Edits {
    let old_ids: HashSet<RowId> = old.iter().map(Row::id).collect();
    let new_ids: HashSet<RowId> = new.iter().map(Row::id).collect();
    let kept_old = old
        .iter()
        .filter(|r| new_ids.contains(&r.id()))
        .map(Row::id);
    let kept_new = new
        .iter()
        .filter(|r| old_ids.contains(&r.id()))
        .map(Row::id);
    let pos_of = |i: usize| u32::try_from(i).unwrap_or(u32::MAX);
    if !kept_old.eq(kept_new) {
        debug_assert!(false, "common rows reordered");
        return Edits {
            splices: vec![Splice {
                pos: 0,
                remove: pos_of(old.len()),
                add: new.to_vec(),
            }],
            updates: Vec::new(),
        };
    }
    let mut edits = Edits::default();
    let mut pending: Option<Splice> = None;
    let (mut i, mut j) = (0, 0);
    loop {
        let (remove, add) = match (old.get(i), new.get(j)) {
            (None, None) => break,
            (Some(o), _) if !new_ids.contains(&o.id()) => (true, None),
            (_, Some(n)) if !old_ids.contains(&n.id()) => (false, Some(*n)),
            (Some(o), Some(n)) => {
                // Common to both, and in the same order: the same row.
                edits.splices.extend(pending.take());
                if o != n {
                    edits.updates.push((pos_of(j), *n));
                }
                i += 1;
                j += 1;
                continue;
            }
            // A common row with nothing left on the other side cannot
            // happen once the common order matches.
            (Some(_), None) | (None, Some(_)) => unreachable!("common rows matched"),
        };
        let s = pending.get_or_insert_with(|| Splice {
            pos: pos_of(i),
            remove: 0,
            add: Vec::new(),
        });
        if remove {
            s.remove += 1;
            i += 1;
        }
        if let Some(n) = add {
            s.add.push(n);
            j += 1;
        }
    }
    edits.splices.extend(pending);
    edits.splices.reverse();
    edits
}

/// A confirmed like / dislike write on one comment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vote {
    Like,
    Unlike,
    Dislike,
    Undislike,
}

impl Vote {
    /// What pressing the like button sends from state `current`.
    pub fn press_like(current: ReplyAction) -> Self {
        if current == ReplyAction::Liked {
            Self::Unlike
        } else {
            Self::Like
        }
    }

    /// What pressing the dislike button sends from state `current`.
    pub fn press_dislike(current: ReplyAction) -> Self {
        if current == ReplyAction::Disliked {
            Self::Undislike
        } else {
            Self::Dislike
        }
    }

    /// The `on` flag of the request (`reply_like` / `reply_dislike`).
    pub fn on(self) -> bool {
        matches!(self, Self::Like | Self::Dislike)
    }
}

/// State and like count after the server confirmed `vote` (PiliPlus):
/// like +1 (a dislike is cleared, count only +1); unlike −1; dislike −1
/// only when it was liked; undislike changes the state only.
pub fn vote_after(action: ReplyAction, like: u64, vote: Vote) -> (ReplyAction, u64) {
    match vote {
        Vote::Like => (ReplyAction::Liked, like.saturating_add(1)),
        Vote::Unlike => (ReplyAction::None, like.saturating_sub(1)),
        Vote::Dislike if action == ReplyAction::Liked => {
            (ReplyAction::Disliked, like.saturating_sub(1))
        }
        Vote::Dislike => (ReplyAction::Disliked, like),
        Vote::Undislike => (ReplyAction::None, like),
    }
}

/// PiliPlus relative timestamp in the local time zone.
pub fn relative_time(ctime: i64, now: i64) -> String {
    relative_time_in(ctime, now, &glib::TimeZone::local())
}

fn relative_time_in(ctime: i64, now: i64, tz: &glib::TimeZone) -> String {
    if ctime <= 0 {
        return String::new();
    }
    let diff = now - ctime;
    if diff < 60 {
        return "刚刚".to_owned();
    }
    if diff < 3600 {
        return format!("{}分钟前", diff / 60);
    }
    if diff < 86_400 {
        return format!("{}小时前", diff / 3600);
    }
    let at = |ts: i64| {
        glib::DateTime::from_unix_utc(ts)
            .ok()
            .and_then(|d| d.to_timezone(tz).ok())
    };
    let (Some(then), Some(today)) = (at(ctime), at(now)) else {
        return String::new();
    };
    let fmt = |f: &str| then.format(f).map(|s| s.to_string()).unwrap_or_default();
    if today.add_days(-1).is_ok_and(|y| y.ymd() == then.ymd()) {
        return format!("昨天 {}", fmt("%H:%M"));
    }
    if diff < 4 * 86_400 {
        return format!("{}天前", diff / 86_400);
    }
    if today.year() == then.year() {
        fmt("%m-%d")
    } else {
        fmt("%Y-%m-%d")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: u64 = 1000;

    fn r(rpid: u64, parent: u64) -> Reply {
        Reply {
            rpid: rpid as i64,
            root: ROOT,
            parent,
            ..Default::default()
        }
    }

    fn tree() -> ReplyTree {
        ReplyTree::new(ROOT as i64)
    }

    fn ids(rows: &[Row]) -> Vec<(u64, u8)> {
        rows.iter().map(|r| (r.rpid, r.depth)).collect()
    }

    /// Apply `edits` like the panel does (splices, then in-place updates)
    /// and check the contract: splices strictly descending, no splice
    /// removes a row that survives or adds one that existed, updates keep
    /// the [`RowId`] at their position, ascending.
    fn apply(rows: &mut Vec<Row>, edits: &Edits) {
        let before: HashSet<RowId> = rows.iter().map(Row::id).collect();
        let mut removed = Vec::new();
        let mut last = u32::MAX;
        for s in &edits.splices {
            assert!(s.pos < last, "strictly descending order");
            assert!(s.remove > 0 || !s.add.is_empty(), "empty splice");
            last = s.pos;
            let p = s.pos as usize;
            removed.extend(rows[p..p + s.remove as usize].iter().map(Row::id));
            for r in &s.add {
                assert!(!before.contains(&r.id()), "re-added {:?}", r.id());
            }
            rows.splice(p..p + s.remove as usize, s.add.iter().copied());
        }
        let mut prev = None;
        for &(pos, row) in &edits.updates {
            assert!(prev.is_none_or(|p| p < pos), "updates ascending");
            prev = Some(pos);
            let slot = &mut rows[pos as usize];
            assert_eq!(slot.id(), row.id(), "update keeps the item");
            assert_ne!(*slot, row, "update changes something");
            *slot = row;
        }
        for id in removed {
            assert!(
                rows.iter().all(|r| r.id() != id),
                "removed {id:?} although it survives"
            );
        }
    }

    /// Forward-search recomputation of the connector fields (the spec).
    fn naive_connect(rows: &[Row]) -> Vec<Row> {
        let lv = |i: usize| row_level(&rows[i]);
        (0..rows.len())
            .map(|i| {
                let v = lv(i);
                let later = || (i + 1..rows.len()).map(lv);
                // Level-p line continues: a level p+1 row before any ≤ p.
                let continues = |p: u8| later().take_while(|&l| l > p).any(|l| l == p + 1);
                let mut rails = 0u8;
                for p in 0..v - 1 {
                    if continues(p) {
                        rails |= 1 << p;
                    }
                }
                Row {
                    last: !continues(v - 1),
                    rails,
                    has_kids: i + 1 < rows.len() && lv(i + 1) == v + 1,
                    ..rows[i]
                }
            })
            .collect()
    }

    /// (rpid, last, rails, has_kids).
    fn links(rows: &[Row]) -> Vec<(u64, bool, u8, bool)> {
        rows.iter()
            .map(|r| (r.rpid, r.last, r.rails, r.has_kids))
            .collect()
    }

    #[test]
    fn connectors_for_the_reddit_shape() {
        // root ─ A ─ B ─ D ─ More(E hidden behind drill-down)
        //        │   └ F
        //        C
        let mut t = tree();
        t.insert_page(vec![
            r(1, ROOT), // A
            r(2, 1),    // B
            r(3, 2),    // D
            r(4, 3),    // E (depth 4)
            r(5, 1),    // F
            r(6, ROOT), // C
        ]);
        let rows = t.rows();
        assert_eq!(
            ids(&rows),
            vec![(1, 1), (2, 2), (3, 3), (3, 4), (5, 2), (6, 1)]
        );
        assert!(!rows[2].more && rows[3].more);
        assert_eq!(rows[3].child_count, 1);
        assert_eq!(
            links(&rows),
            vec![
                (1, false, 0b00, true),
                // B: F follows at level 2; the root line passes (C follows).
                (2, false, 0b01, true),
                // D: truncated at depth 3; its vertical line runs down to More(3).
                (3, true, 0b11, true),
                // More(3): last at level 4; rails for root (0) and A (1).
                (3, true, 0b11, false),
                (5, true, 0b01, false),
                (6, true, 0b00, false),
            ]
        );
        assert_eq!(rows, naive_connect(&rows));
        assert!(t.has_rows());
    }

    #[test]
    fn connectors_follow_collapse_and_inserts() {
        let mut t = tree();
        let mut rows = Vec::new();
        apply(&mut rows, &t.insert_page(vec![r(1, ROOT), r(2, 1)]));
        assert_eq!(links(&rows), vec![(1, true, 0, true), (2, true, 0, false)]);
        // A new level-1 sibling: A is no longer last, B gains the root rail.
        apply(&mut rows, &t.insert_page(vec![r(3, ROOT)]));
        assert_eq!(rows, t.rows());
        assert_eq!(
            links(&rows),
            vec![
                (1, false, 0, true),
                (2, true, 1, false),
                (3, true, 0, false)
            ]
        );
        // Collapse A: no kids drawn, still not last.
        apply(&mut rows, &t.toggle(1));
        assert_eq!(rows, t.rows());
        assert_eq!(
            links(&rows),
            vec![(1, false, 0, false), (3, true, 0, false)]
        );
        apply(&mut rows, &t.toggle(1));
        assert_eq!(rows, t.rows());
        assert_eq!(rows, naive_connect(&rows));
    }

    #[test]
    fn empty_tree_has_no_rows() {
        assert!(!tree().has_rows());
    }

    #[test]
    fn cross_page_attach() {
        let mut t = tree();
        t.insert_page(vec![r(1, ROOT), r(2, ROOT)]);
        t.insert_page(vec![r(3, 1), r(4, 3), r(5, 2)]);
        assert_eq!(ids(&t.rows()), vec![(1, 1), (3, 2), (4, 3), (2, 1), (5, 2)]);
        assert_eq!(t.rows()[0].child_count, 2);
        assert_eq!(t.len(), 5);
        assert_eq!(t.get(4).map(|x| x.parent), Some(3));
    }

    fn placeholders(rows: &[Row]) -> Vec<(u64, Option<Placeholder>)> {
        rows.iter().map(|r| (r.rpid, r.placeholder)).collect()
    }

    #[test]
    fn orphan_goes_under_missing_placeholder() {
        let mut t = tree();
        let mut rows = Vec::new();
        // 2 and 4 reply to the unloaded 999; 3 has no parent (level 1).
        apply(
            &mut rows,
            &t.insert_page(vec![r(1, ROOT), r(2, 999), r(3, 0), r(4, 999)]),
        );
        assert_eq!(rows, t.rows());
        assert_eq!(
            ids(&rows),
            vec![(1, 1), (999, 1), (2, 2), (4, 2), (3, 1)],
            "one shared placeholder, placed at its first child's arrival"
        );
        assert_eq!(
            placeholders(&rows),
            vec![
                (1, None),
                (999, Some(Placeholder::Missing)),
                (2, None),
                (4, None),
                (3, None)
            ]
        );
        assert_eq!(rows[1].child_count, 2);
        assert_eq!(t.len(), 4, "the placeholder is not a loaded reply");
        let stub = t.get(999).expect("stub");
        assert_eq!((stub.rpid, stub.root, stub.text.as_str()), (999, ROOT, ""));
        // A later reply to the placeholder's child nests below it.
        apply(&mut rows, &t.insert_page(vec![r(5, 2)]));
        assert_eq!(rows, t.rows());
        assert_eq!(rows[1].child_count, 3);
        assert_eq!(t.position(5), Some(3));
        // A reply pointing at itself is not its own parent.
        t.insert_page(vec![r(6, 6)]);
        assert_eq!(t.rows().last().map(|r| (r.rpid, r.depth)), Some((6, 1)));
    }

    #[test]
    fn late_parent_replaces_placeholder_in_place() {
        let mut t = tree();
        let mut rows = Vec::new();
        apply(&mut rows, &t.insert_page(vec![r(2, 999), r(1, ROOT)]));
        let mut real = r(999, 1);
        real.text = "真实内容".into();
        let e = t.insert_page(vec![real]);
        assert!(e.splices.is_empty(), "filled in place: {e:?}");
        assert_eq!(e.updates.len(), 1);
        assert_eq!((e.updates[0].0, e.updates[0].1.rpid), (0, 999));
        apply(&mut rows, &e);
        assert_eq!(rows, t.rows());
        // Position and level stay although its own parent is node 1.
        assert_eq!(ids(&rows), vec![(999, 1), (2, 2), (1, 1)]);
        assert_eq!(rows[0].placeholder, None);
        assert_eq!(t.get(999).map(|x| x.text.as_str()), Some("真实内容"));
        assert_eq!(t.len(), 3);
        // A second copy is an ordinary duplicate.
        assert!(t.insert_page(vec![r(999, ROOT)]).is_empty());
    }

    #[test]
    fn insert_shown_expands_collapsed_ancestors() {
        let mut t = tree();
        let mut rows = Vec::new();
        apply(
            &mut rows,
            &t.insert_page(vec![r(1, ROOT), r(2, 1), r(3, 2), r(4, ROOT)]),
        );
        apply(&mut rows, &t.toggle(2));
        apply(&mut rows, &t.toggle(1));
        assert_eq!(ids(&rows), vec![(1, 1), (4, 1)]);
        let e = t.insert_shown(r(5, 3));
        assert!(
            e.splices.iter().all(|sp| sp.remove == 0),
            "adds only: {e:?}"
        );
        apply(&mut rows, &e);
        assert_eq!(rows, t.rows());
        assert_eq!(
            ids(&rows),
            vec![(1, 1), (2, 2), (3, 3), (3, 4), (4, 1)],
            "both collapsed ancestors opened; depth 4 sits behind More(3)"
        );
        assert!(!rows[2].more && rows[3].more);
        assert_eq!(t.position(3), Some(2));
        assert_eq!(t.position(5), None);
        assert!(t.set_focus(Some(3)));
        assert_eq!(t.position(5), Some(0));
        assert!(t.set_focus(None));
        // Already shown: a plain insert.
        let e = t.insert_shown(r(6, ROOT));
        apply(&mut rows, &e);
        assert_eq!(rows, t.rows());
        assert_eq!(t.position(6), Some(5));
        // A duplicate changes nothing.
        assert!(t.insert_shown(r(6, ROOT)).is_empty());
    }

    #[test]
    fn mark_deleted_keeps_children() {
        let mut t = tree();
        let mut rows = Vec::new();
        let mut a = r(1, ROOT);
        a.text = "要删的".into();
        a.like = 5;
        apply(&mut rows, &t.insert_page(vec![a, r(2, 1), r(3, ROOT)]));
        let e = t.mark_deleted(1);
        assert!(e.splices.is_empty());
        assert_eq!(e.updates.len(), 1);
        assert_eq!(e.updates[0].0, 0);
        assert_eq!(e.updates[0].1.placeholder, Some(Placeholder::Deleted));
        apply(&mut rows, &e);
        assert_eq!(rows, t.rows());
        assert_eq!(ids(&rows), vec![(1, 1), (2, 2), (3, 1)]);
        let stub = t.get(1).expect("stub");
        assert_eq!((stub.text.as_str(), stub.like, stub.parent), ("", 0, ROOT));
        assert_eq!(t.len(), 3, "a deleted reply still counts as loaded");
        assert!(t.mark_deleted(1).is_empty(), "already deleted");
        assert!(t.mark_deleted(42).is_empty(), "unknown");
        // Missing placeholders cannot be deleted, and a deleted node is
        // not filled in again.
        t.insert_page(vec![r(4, 999)]);
        assert!(t.mark_deleted(999).is_empty());
        assert!(t.insert_page(vec![r(1, ROOT)]).is_empty());
        // Replies to a deleted node still nest under it.
        t.insert_page(vec![r(5, 1)]);
        assert_eq!(t.position(5), Some(2));
    }

    #[test]
    fn vote_transitions() {
        use ReplyAction::{Disliked, Liked, None};
        assert_eq!(vote_after(None, 3, Vote::Like), (Liked, 4));
        assert_eq!(vote_after(Disliked, 3, Vote::Like), (Liked, 4));
        assert_eq!(vote_after(Liked, 4, Vote::Unlike), (None, 3));
        assert_eq!(vote_after(Liked, 0, Vote::Unlike), (None, 0));
        assert_eq!(vote_after(Liked, 4, Vote::Dislike), (Disliked, 3));
        assert_eq!(vote_after(None, 4, Vote::Dislike), (Disliked, 4));
        assert_eq!(vote_after(Disliked, 4, Vote::Undislike), (None, 4));

        assert_eq!(Vote::press_like(None), Vote::Like);
        assert_eq!(Vote::press_like(Disliked), Vote::Like);
        assert_eq!(Vote::press_like(Liked), Vote::Unlike);
        assert_eq!(Vote::press_dislike(Liked), Vote::Dislike);
        assert_eq!(Vote::press_dislike(Disliked), Vote::Undislike);
        assert!(Vote::Like.on() && Vote::Dislike.on());
        assert!(!Vote::Unlike.on() && !Vote::Undislike.on());
    }

    #[test]
    fn duplicates_root_and_negative_skipped() {
        let mut t = tree();
        t.insert_page(vec![r(1, ROOT)]);
        let mut neg = r(0, ROOT);
        neg.rpid = -5;
        let e = t.insert_page(vec![r(1, ROOT), r(ROOT, ROOT), neg]);
        assert!(e.is_empty());
        assert_eq!(t.len(), 1);
    }

    #[test]
    fn collapsed_node_counts_hidden_descendants() {
        let mut t = tree();
        t.insert_page(vec![r(1, ROOT), r(2, 1), r(9, ROOT)]);
        t.toggle(1);
        assert_eq!(ids(&t.rows()), vec![(1, 1), (9, 1)]);
        let mut rows = t.rows();
        let s = t.insert_page(vec![r(3, 2), r(4, 1)]);
        apply(&mut rows, &s);
        assert_eq!(rows, t.rows());
        assert_eq!(ids(&rows), vec![(1, 1), (9, 1)]);
        assert_eq!(rows[0].child_count, 3);
        assert!(rows[0].collapsed);
        assert_eq!(t.position(3), None);
        // Expand: hidden subtree comes back in order.
        let s = t.toggle(1);
        apply(&mut rows, &s);
        assert_eq!(rows, t.rows());
        assert_eq!(ids(&rows), vec![(1, 1), (2, 2), (3, 3), (4, 2), (9, 1)]);
        assert_eq!(t.position(4), Some(3));
    }

    #[test]
    fn inserts_update_ancestors_in_place() {
        let mut t = tree();
        let mut rows = Vec::new();
        apply(&mut rows, &t.insert_page(vec![r(1, ROOT), r(2, ROOT)]));
        let e = t.insert_page(vec![r(3, 1), r(4, 2)]);
        // Pure inserts after 1 and after 2; both parents only update.
        assert!(e.splices.iter().all(|s| s.remove == 0));
        assert_eq!(
            e.splices.iter().map(|s| s.pos).collect::<Vec<_>>(),
            vec![2, 1]
        );
        assert_eq!(
            e.updates
                .iter()
                .map(|&(p, r)| (p, r.rpid))
                .collect::<Vec<_>>(),
            vec![(0, 1), (2, 2)]
        );
        apply(&mut rows, &e);
        assert_eq!(rows, t.rows());
    }

    #[test]
    fn toggle_updates_the_node_and_splices_its_subtree() {
        let mut t = tree();
        let mut rows = Vec::new();
        apply(
            &mut rows,
            &t.insert_page(vec![r(1, ROOT), r(2, 1), r(3, 2), r(4, ROOT)]),
        );
        let e = t.toggle(1);
        assert_eq!(e.splices.len(), 1);
        assert_eq!((e.splices[0].pos, e.splices[0].remove), (1, 2));
        assert!(e.splices[0].add.is_empty());
        assert_eq!(e.updates.len(), 1);
        assert_eq!(e.updates[0].1.rpid, 1);
        assert!(e.updates[0].1.collapsed);
        apply(&mut rows, &e);
        assert_eq!(rows, t.rows());
        let e = t.toggle(1);
        assert_eq!(e.splices.len(), 1);
        assert_eq!((e.splices[0].pos, e.splices[0].remove), (1, 0));
        assert_eq!(e.splices[0].add.len(), 2);
        assert_eq!(e.updates.iter().map(|u| u.0).collect::<Vec<_>>(), vec![0]);
        apply(&mut rows, &e);
        assert_eq!(rows, t.rows());
    }

    #[test]
    fn toggle_unknown_is_noop() {
        let mut t = tree();
        t.insert_page(vec![r(1, ROOT)]);
        assert!(t.toggle(42).is_empty());
    }

    #[test]
    fn splices_match_rows_over_random_ops() {
        // Small LCG: deterministic, no extra dependency.
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = move |m: u64| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % m
        };
        for _ in 0..50 {
            let mut t = tree();
            let mut rows: Vec<Row> = Vec::new();
            let mut next_id = 1u64;
            for _ in 0..20 {
                let op = next(6);
                if op <= 1 && next_id > 1 {
                    let id = 1 + next(next_id - 1);
                    apply(&mut rows, &t.toggle(id));
                } else if op == 2 && next_id > 1 {
                    let len = t.len();
                    let e = t.mark_deleted(1 + next(next_id - 1));
                    assert!(e.splices.is_empty(), "delete only updates");
                    assert!(e.updates.len() <= 1);
                    assert_eq!(t.len(), len);
                    apply(&mut rows, &e);
                } else {
                    let mut page = Vec::new();
                    for _ in 0..next(6) {
                        // Parent: root, an earlier id, a dup, or a missing one.
                        let parent = match next(4) {
                            0 => ROOT,
                            3 => 50_000 + next(10),
                            _ => 1 + next(next_id),
                        };
                        // Id: new, a dup, or a late-arriving missing parent.
                        let id = match next(10) {
                            0 if next_id > 1 => 1 + next(next_id - 1),
                            1 => 50_000 + next(10),
                            _ => {
                                next_id += 1;
                                next_id - 1
                            }
                        };
                        page.push(r(id, parent));
                    }
                    let e = t.insert_page(page);
                    assert!(e.splices.iter().all(|sp| sp.remove == 0), "inserts only");
                    apply(&mut rows, &e);
                }
                // Every row has a node (placeholders carry their own id),
                // and only `Missing` placeholders are left out of `len`.
                for row in &rows {
                    let reply = t.get(row.rpid).expect("row has a node");
                    assert_eq!(reply.rpid as u64, row.rpid);
                }
                let missing = t
                    .nodes
                    .values()
                    .filter(|n| n.placeholder == Some(Placeholder::Missing))
                    .count();
                assert_eq!(t.nodes.len() - t.len(), missing);
                assert_eq!(rows, t.rows());
                assert_eq!(rows, naive_connect(&rows));
                assert_eq!(t.has_rows(), !rows.is_empty());
                for (i, row) in rows.iter().enumerate() {
                    if !row.more {
                        assert_eq!(t.position(row.rpid), Some(i as u32));
                    }
                }
            }
        }
    }

    #[test]
    fn diff_handles_removals() {
        let a = Row {
            rpid: 1,
            depth: 1,
            child_count: 0,
            collapsed: false,
            more: false,
            last: false,
            rails: 0,
            has_kids: false,
            placeholder: None,
        };
        let b = Row { rpid: 2, ..a };
        let c = Row { rpid: 3, ..a };
        let mut rows = vec![a, b, c];
        apply(&mut rows, &diff(&[a, b, c], &[a, c]));
        assert_eq!(rows, vec![a, c]);
        // A changed survivor next to a removal: removal splice + update.
        let a2 = Row { last: true, ..a };
        let e = diff(&[a, b, c], &[a2, c]);
        assert_eq!(e.splices.len(), 1);
        assert_eq!(e.updates, vec![(0, a2)]);
        let mut rows = vec![a, b, c];
        apply(&mut rows, &e);
        assert_eq!(rows, vec![a2, c]);
    }

    // 2026-11-07 12:00:00 UTC.
    const NOW: i64 = 1_794_052_800;

    fn rel(ctime: i64) -> String {
        relative_time_in(ctime, NOW, &glib::TimeZone::utc())
    }

    #[test]
    fn relative_time_branches() {
        assert_eq!(rel(NOW - 10), "刚刚");
        assert_eq!(rel(NOW + 30), "刚刚");
        assert_eq!(rel(NOW - 5 * 60), "5分钟前");
        assert_eq!(rel(NOW - 3 * 3600), "3小时前");
        // 2026-11-06 08:30 UTC: > 24 h ago, yesterday on the calendar.
        assert_eq!(rel(NOW - 86_400 - 3 * 3600 - 30 * 60), "昨天 08:30");
        assert_eq!(rel(NOW - 3 * 86_400), "3天前");
        assert_eq!(rel(NOW - 10 * 86_400), "10-28");
        assert_eq!(rel(NOW - 400 * 86_400), "2025-10-03");
        assert_eq!(rel(0), "");
    }

    #[test]
    fn depth3_more_rails_and_incremental_edits() {
        // Depth-3 D followed by sibling D2 keeps bit 2 (level-2 rail) on More(D).
        let mut t = tree();
        let mut rows = Vec::new();
        apply(
            &mut rows,
            &t.insert_page(vec![
                r(1, ROOT), // level 1
                r(2, 1),    // level 2
                r(3, 2),    // level 3 (D)
                r(4, 2),    // level 3 sibling (D2)
                r(5, 1),    // level 2 sibling
                r(6, ROOT), // level 1 sibling
            ]),
        );
        assert_eq!(rows, t.rows());

        // First depth-4 child under D inserts More(3) and updates ancestors + D in place.
        let e = t.insert_page(vec![r(7, 3)]);
        assert_eq!(e.splices.len(), 1);
        assert_eq!((e.splices[0].pos, e.splices[0].remove), (3, 0));
        assert!(e.splices[0].add[0].more);
        assert_eq!(e.splices[0].add[0].rpid, 3);
        apply(&mut rows, &e);
        assert_eq!(rows, t.rows());
        assert_eq!(rows[2].rpid, 3);
        assert!(!rows[2].last && rows[2].has_kids && !rows[2].collapsed);
        assert!(rows[3].more);
        assert_eq!(
            (rows[3].rpid, rows[3].child_count, rows[3].rails),
            (3, 1, 0b111)
        );
        assert_eq!(rows, naive_connect(&rows));

        // Second deeper child (depth 5) updates More(3).child_count in place, zero splices.
        let e = t.insert_page(vec![r(8, 7)]);
        assert!(e.splices.is_empty());
        assert!(
            e.updates
                .iter()
                .any(|(_, u)| u.more && u.rpid == 3 && u.child_count == 2)
        );
        apply(&mut rows, &e);
        assert_eq!(rows, t.rows());
        assert_eq!(rows[3].child_count, 2);

        // Collapsing level-2 ancestor removes D, More(D), and D2 together.
        let e = t.toggle(2);
        apply(&mut rows, &e);
        assert_eq!(rows, t.rows());
        assert_eq!(ids(&rows), vec![(1, 1), (2, 2), (5, 2), (6, 1)]);
        apply(&mut rows, &t.toggle(2));
        assert_eq!(rows, t.rows());
    }

    #[test]
    fn focus_drill_down_path_vote_and_delete() {
        let mut t = tree();
        // Chain 1 -> 2 -> 3 -> 4 -> 5 -> 6 -> 7 -> 8 (depths 1..=8)
        let mut page = vec![r(1, ROOT)];
        for id in 2..=8u64 {
            page.push(r(id, id - 1));
        }
        t.insert_page(page);
        assert_eq!(t.descendant_count(3), 5);
        assert_eq!(t.focus_path_for(1), Some(vec![]));
        assert_eq!(t.focus_path_for(3), Some(vec![]));
        assert_eq!(t.focus_path_for(4), Some(vec![3]));
        assert_eq!(t.focus_path_for(6), Some(vec![3]));
        assert_eq!(t.focus_path_for(7), Some(vec![3, 6]));
        assert_eq!(t.focus_path_for(8), Some(vec![3, 6]));
        assert_eq!(t.focus_path_for(999), None);

        assert!(!t.set_focus(Some(999)));
        assert_eq!(t.focus(), None);
        assert!(t.set_focus(Some(3)));
        assert_eq!(t.focus(), Some(3));
        assert!(t.has_rows());
        assert_eq!(ids(&t.rows()), vec![(4, 1), (5, 2), (6, 3), (6, 4)]);
        assert!(t.rows()[3].more && t.rows()[3].rpid == 6);
        assert_eq!(t.position(6), Some(2));
        assert_eq!(t.position(7), None);

        assert!(t.set_focus(Some(6)));
        assert_eq!(ids(&t.rows()), vec![(7, 1), (8, 2)]);
        assert_eq!(t.position(8), Some(1));

        // set_vote and mark_deleted on node 6 preserve children.
        t.set_vote(6, ReplyAction::Liked, 9);
        let r6 = t.get(6).unwrap();
        assert_eq!((r6.action, r6.like), (ReplyAction::Liked, 9));
        assert_eq!(t.node_placeholder(6), None);
        t.mark_deleted(6);
        assert_eq!(t.node_placeholder(6), Some(Placeholder::Deleted));
        assert_eq!(ids(&t.rows()), vec![(7, 1), (8, 2)]);
        assert!(t.has_rows());
    }
}
