//! Live-region suppression across modal open/close cycles in `A11yTree`.

use accesskit::{Action, ActionData, ActionRequest, Live, Node, NodeId, Point, Rect, Role, TreeId, TreeUpdate};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{AccessibilityLink, Cx, El, Env, Link, Live as LiveValue, LiveRegion, Runtime, ScrollSpec, col, el, row, text};

/// Minimal mirror of AccessKit's consumer tree and platform live-region announcement rules
/// (`accesskit_macos` `event.rs:236-241,299-309`, `accesskit_windows` `adapter.rs:256-263,313-325`,
/// `accesskit_atspi_common` `adapter.rs:72-78`): tracks active nodes, inherited `live()`, and
/// every announcement fired on `node_added` or `node_updated`.
#[derive(Default)]
struct AdapterMirror {
    root: Option<NodeId>,
    nodes: FxHashMap<NodeId, Node>,
    parent: FxHashMap<NodeId, NodeId>,
}

impl AdapterMirror {
    fn init(&mut self, update: TreeUpdate) {
        self.root = Some(update.tree.expect("initial update carries TreeInfo").root);
        self.nodes.clear();
        self.parent.clear();
        for (id, node) in update.nodes {
            for &child in node.children() {
                self.parent.insert(child, id);
            }
            self.nodes.insert(id, node);
        }
        self.prune_unreachable();
    }

    fn apply(&mut self, update: TreeUpdate) -> Vec<(String, Live)> {
        let mut old_state: FxHashMap<NodeId, (Option<String>, Live)> = FxHashMap::default();
        for (id, _) in &update.nodes {
            if self.nodes.contains_key(id) {
                old_state.insert(*id, (self.spoken_label(*id), self.effective_live(*id)));
            }
        }
        let mut added = Vec::new();
        let mut updated = Vec::new();
        for (id, node) in update.nodes {
            for &child in node.children() {
                self.parent.insert(child, id);
            }
            match self.nodes.get(&id) {
                Some(old) if old == &node => {}
                Some(_) => {
                    self.nodes.insert(id, node);
                    updated.push(id);
                }
                None => {
                    self.nodes.insert(id, node);
                    added.push(id);
                }
            }
        }
        self.prune_unreachable();
        let mut announced = Vec::new();
        for id in added {
            if !self.nodes.contains_key(&id) { continue; }
            let live = self.effective_live(id);
            if live != Live::Off && let Some(label) = self.spoken_label(id) {
                announced.push((label, live));
            }
        }
        for id in updated {
            if !self.nodes.contains_key(&id) { continue; }
            let live = self.effective_live(id);
            let label = self.spoken_label(id);
            if live != Live::Off && let Some(text) = label {
                let (old_label, old_live) = old_state.get(&id).cloned().unwrap_or((None, Live::Off));
                if old_label.as_deref() != Some(text.as_str()) || live != old_live {
                    announced.push((text, live));
                }
            }
        }
        announced
    }

    fn prune_unreachable(&mut self) {
        let Some(root) = self.root else { return };
        let mut reachable = FxHashSet::default();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if !reachable.insert(id) { continue; }
            if let Some(node) = self.nodes.get(&id) {
                stack.extend_from_slice(node.children());
            }
        }
        self.nodes.retain(|id, _| reachable.contains(id));
        self.parent.retain(|id, _| reachable.contains(id));
    }

    fn effective_live(&self, mut id: NodeId) -> Live {
        loop {
            let Some(node) = self.nodes.get(&id) else { return Live::Off };
            if let Some(live) = node.live() { return live; }
            let Some(&parent) = self.parent.get(&id) else { return Live::Off };
            id = parent;
        }
    }

    fn spoken_label(&self, id: NodeId) -> Option<String> {
        let node = self.nodes.get(&id)?;
        if node.role() == Role::Label {
            node.value().map(str::to_owned)
        } else {
            node.label().map(str::to_owned)
        }
    }

    fn by_key(&self, key: &str) -> Option<(NodeId, &Node)> {
        self.nodes.iter().find(|(_, n)| n.author_id() == Some(key)).map(|(id, n)| (*id, n))
    }
}

struct StatusModal {
    open: bool,
    status: String,
    pad: f32,
}

fn status_modal_view(s: &StatusModal, _: &mut Cx<StatusModal>) -> El {
    let mut root = col().size(400.0, 400.0).padding(s.pad)
        .child(text(s.status.as_str()).key("status").role("status"))
        .child(row().key("more").role("button").label("More").size(80.0, 30.0)
            .on_press(|s: &mut StatusModal| s.open = true));
    if s.open {
        root = root.child(
            col().key("sheet").role("dialog").label("Options").size(200.0, 100.0)
                .modal(true, |s: &mut StatusModal| s.open = false)
                .child(row().key("close").role("button").label("Close").size(60.0, 30.0)
                    .on_press(|s: &mut StatusModal| s.open = false)),
        );
    }
    root
}

#[test]
fn closing_modal_does_not_reannounce_unchanged_live_region() {
    let mut rt = Runtime::new(
        StatusModal { open: false, status: "Synced".into(), pad: 0.0 },
        status_modal_view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    link.activate();
    let mut mirror = AdapterMirror::default();
    mirror.init(link.service(&mut rt, "Window").expect("initial tree"));
    assert_eq!(mirror.by_key("status").unwrap().1.live(), Some(Live::Polite));

    // Opening the modal prunes the background status line.
    rt.update(|s, _| s.open = true);
    rt.frame(1.0 / 60.0);
    let open_heard = mirror.apply(link.service(&mut rt, "Window").expect("modal open"));
    assert!(mirror.by_key("status").is_none(), "background status is pruned behind an open modal");
    assert!(open_heard.is_empty(), "opening modal announced: {open_heard:?}");

    // Closing the modal returns the unchanged status line muted, so nothing is re-announced.
    rt.update(|s, _| s.open = false);
    rt.frame(2.0 / 60.0);
    let close_heard = mirror.apply(link.service(&mut rt, "Window").expect("modal close"));
    assert!(mirror.by_key("status").is_some(), "status returns after modal closes");
    assert_eq!(mirror.by_key("status").unwrap().1.live(), Some(Live::Off));
    assert!(close_heard.is_empty(), "unchanged status must not re-announce on modal close: {close_heard:?}");

    // Moving layout bounds while muted must not unmute or announce the status line.
    rt.update(|s, _| s.pad = 16.0);
    rt.frame(3.0 / 60.0);
    let resize_heard = mirror.apply(link.service(&mut rt, "Window").expect("bounds moved"));
    assert_eq!(mirror.by_key("status").unwrap().1.live(), Some(Live::Off));
    assert!(resize_heard.is_empty(), "layout shift must not unmute: {resize_heard:?}");

    // A second modal open/close while still muted keeps it silent.
    rt.update(|s, _| s.open = true);
    rt.frame(4.0 / 60.0);
    assert!(mirror.apply(link.service(&mut rt, "Window").expect("second modal open")).is_empty());
    rt.update(|s, _| s.open = false);
    rt.frame(5.0 / 60.0);
    let second_close = mirror.apply(link.service(&mut rt, "Window").expect("second modal close"));
    assert!(second_close.is_empty(), "second modal close must stay silent: {second_close:?}");

    // Changing the status text restores its live setting and announces the new text once.
    rt.update(|s, _| s.status = "Saving...".into());
    rt.frame(6.0 / 60.0);
    let change_heard = mirror.apply(link.service(&mut rt, "Window").expect("status changed"));
    assert_eq!(mirror.by_key("status").unwrap().1.live(), Some(Live::Polite));
    assert_eq!(change_heard, vec![("Saving...".into(), Live::Polite)]);
}

#[test]
fn closing_modal_announces_live_region_whose_text_changed_while_modal_open() {
    let mut rt = Runtime::new(
        StatusModal { open: false, status: "Synced".into(), pad: 0.0 },
        status_modal_view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    link.activate();
    let mut mirror = AdapterMirror::default();
    mirror.init(link.service(&mut rt, "Window").expect("initial tree"));

    rt.update(|s, _| s.open = true);
    rt.frame(1.0 / 60.0);
    assert!(mirror.apply(link.service(&mut rt, "Window").expect("modal open")).is_empty());

    // Text changes while behind the modal.
    rt.update(|s, _| s.status = "Synced 2 files".into());
    rt.frame(2.0 / 60.0);
    if let Some(u) = link.service(&mut rt, "Window") {
        assert!(mirror.apply(u).is_empty());
    }

    // Closing the modal reveals the new text and announces it once.
    rt.update(|s, _| s.open = false);
    rt.frame(3.0 / 60.0);
    let close_heard = mirror.apply(link.service(&mut rt, "Window").expect("modal close"));
    assert_eq!(mirror.by_key("status").unwrap().1.live(), Some(Live::Polite));
    assert_eq!(close_heard, vec![("Synced 2 files".into(), Live::Polite)]);
}

#[test]
fn closing_modal_handles_container_live_regions_and_stacked_modals() {
    struct State {
        modal1: bool,
        modal2: bool,
        lines: Vec<String>,
        banner: String,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().size(400.0, 400.0)
            .child(
                col().key("log").role("log").size(300.0, 100.0)
                    .children(s.lines.iter().enumerate().map(|(i, l)| text(l.as_str()).key(format!("l{i}")))),
            )
            .child(
                row().key("banner").role("status").size(300.0, 30.0)
                    .child(text(s.banner.as_str()).key("words"))
                    .child(text("2m ago").key("when").live_region(LiveRegion::Off)),
            );
        if s.modal1 {
            let mut m1 = col().key("m1").role("dialog").label("First").size(200.0, 120.0)
                .modal(true, |s: &mut State| s.modal1 = false)
                .child(text("Step 1").key("m1-status").role("status"));
            if s.modal2 {
                m1 = m1.child(
                    col().key("m2").role("dialog").label("Second").size(150.0, 80.0)
                        .modal(true, |s: &mut State| s.modal2 = false)
                        .child(text("Confirm").key("m2-text")),
                );
            }
            root = root.child(m1);
        }
        root
    }

    let mut rt = Runtime::new(
        State { modal1: false, modal2: false, lines: vec!["Line 1".into()], banner: "Online".into() },
        view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    link.activate();
    let mut mirror = AdapterMirror::default();
    mirror.init(link.service(&mut rt, "Window").expect("initial tree"));

    // Open modal 1: background pruned; modal 1's own status is new so it announces.
    rt.update(|s, _| s.modal1 = true);
    rt.frame(1.0 / 60.0);
    let m1_open = mirror.apply(link.service(&mut rt, "Window").expect("m1 open"));
    assert_eq!(m1_open, vec![("Step 1".into(), Live::Polite)]);

    // Open modal 2 on top of modal 1: m1-status is now pruned too.
    rt.update(|s, _| s.modal2 = true);
    rt.frame(2.0 / 60.0);
    assert!(mirror.apply(link.service(&mut rt, "Window").expect("m2 open")).is_empty());

    // Close modal 2: m1-status returns unchanged and stays silent; background stays pruned.
    rt.update(|s, _| s.modal2 = false);
    rt.frame(3.0 / 60.0);
    let m2_close = mirror.apply(link.service(&mut rt, "Window").expect("m2 close"));
    assert!(m2_close.is_empty(), "m1-status must not re-announce when m2 closes: {m2_close:?}");
    assert!(mirror.by_key("log").is_none());

    // Close modal 1: log, banner and their text children return unchanged and stay silent.
    rt.update(|s, _| s.modal1 = false);
    rt.frame(4.0 / 60.0);
    let m1_close = mirror.apply(link.service(&mut rt, "Window").expect("m1 close"));
    assert!(m1_close.is_empty(), "background containers must not re-announce: {m1_close:?}");

    // Appending a new line to the log unmutes the log and announces only the new line.
    rt.update(|s, _| s.lines.push("Line 2".into()));
    rt.frame(5.0 / 60.0);
    let log_heard = mirror.apply(link.service(&mut rt, "Window").expect("new log line"));
    assert_eq!(log_heard, vec![("Line 2".into(), Live::Polite)]);

    // Updating the banner unmutes it while keeping its explicit LiveRegion::Off child off.
    rt.update(|s, _| s.banner = "Offline".into());
    rt.frame(6.0 / 60.0);
    let banner_heard = mirror.apply(link.service(&mut rt, "Window").expect("banner changed"));
    assert!(banner_heard.iter().any(|(t, l)| t.contains("Offline") && *l == Live::Polite), "{banner_heard:?}");
    assert_eq!(mirror.by_key("when").unwrap().1.live(), Some(Live::Off));
}

#[test]
fn unmounting_and_remounting_live_region_without_modal_still_announces() {
    fn view(shown: &bool, _: &mut Cx<bool>) -> El {
        let mut root = col().size(300.0, 200.0);
        if *shown {
            root = root.child(text("Saved").key("toast").role("status"));
        }
        root
    }
    let mut rt = Runtime::new(true, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    link.activate();
    let mut mirror = AdapterMirror::default();
    mirror.init(link.service(&mut rt, "Window").expect("initial tree"));

    rt.update(|s, _| *s = false);
    rt.frame(1.0 / 60.0);
    assert!(mirror.apply(link.service(&mut rt, "Window").expect("toast gone")).is_empty());

    rt.update(|s, _| *s = true);
    rt.frame(2.0 / 60.0);
    let heard = mirror.apply(link.service(&mut rt, "Window").expect("fresh toast"));
    assert_eq!(heard, vec![("Saved".into(), Live::Polite)]);
}

#[test]
fn activating_while_modal_open_does_not_announce_unchanged_background_on_close() {
    let mut rt = Runtime::new(
        StatusModal { open: true, status: "Synced".into(), pad: 0.0 },
        status_modal_view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    link.activate();
    let mut mirror = AdapterMirror::default();
    mirror.init(link.service(&mut rt, "Window").expect("initial tree while modal open"));
    assert!(mirror.by_key("status").is_none());

    rt.update(|s, _| s.open = false);
    rt.frame(1.0 / 60.0);
    let heard = mirror.apply(link.service(&mut rt, "Window").expect("modal close"));
    assert_eq!(mirror.by_key("status").unwrap().1.live(), Some(Live::Off));
    assert!(heard.is_empty(), "unchanged status must stay quiet on close after mid-modal activation: {heard:?}");
}

fn find_json<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    if v["key"] == key { return Some(v); }
    v["children"].as_array()?.iter().find_map(|c| find_json(c, key))
}

#[test]
fn virtual_list_headings_take_no_position_and_options_set_list_size() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 600.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(
            col().key("list").role("listbox").label("Files").growth(crate::GrowthSpec::default())
                .virtual_rows(20, 24.0, |_: &(), i| format!("r{i}").into(), |_: &(), i| {
                    if i == 0 || i == 11 {
                        text(format!("Group {i}")).h(24.0).role("heading")
                    } else {
                        let pos = if i < 11 { i } else { i - 1 };
                        text(format!("Item {i}")).h(24.0).role("option").position_in_set(pos, 18)
                    }
                }),
        )
    }
    let mut rt = Runtime::new((), view, (300.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.016);
    let tree = rt.accessibility_json();
    let list = find_json(&tree, "list").unwrap();
    assert_eq!(list["setSize"], 18, "explicit option set size excludes headings");
    let h0 = find_json(&tree, "r0").unwrap();
    assert_eq!(h0["role"], "heading");
    assert!(h0["position"].is_null(), "heading in virtual_rows must take no position: {h0}");
    let h11 = find_json(&tree, "r11").unwrap();
    assert_eq!(h11["role"], "heading");
    assert!(h11["position"].is_null(), "second heading in virtual_rows must take no position: {h11}");
    let opt1 = find_json(&tree, "r1").unwrap();
    assert_eq!(opt1["position"], 1);
    let opt12 = find_json(&tree, "r12").unwrap();
    assert_eq!(opt12["position"], 11);
}

#[test]
fn item_set_size_never_overwrites_non_set_row_or_shallower_tree_level() {
    fn grid_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(600.0, 300.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(
            col().key("grid").role("grid").label("Icons").growth(crate::GrowthSpec::default())
                .virtual_rows(5, 30.0, |_: &(), i| format!("line{i}").into(), |_: &(), i| {
                    row().h(30.0).role("row").children((0..4).map(move |c| {
                        text(format!("tile {}", i * 4 + c))
                            .key(format!("c{c}"))
                            .role("gridcell")
                            .position_in_set(i * 4 + c + 1, 20)
                    }))
                }),
        )
    }
    let mut rt = Runtime::new((), grid_view, (600.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.016);
    let tree = rt.accessibility_json();
    let grid = find_json(&tree, "grid").unwrap();
    assert!(grid["setSize"].is_null(), "grid uses rowCount, not setSize: {grid}");
    assert_eq!(grid["rowCount"], 5);
    let line0 = find_json(&tree, "line0").unwrap();
    assert!(line0["setSize"].is_null(), "gridcell position_in_set must not overwrite row setSize: {line0}");
    assert!(line0["position"].is_null(), "row in plain grid uses rowIndex, not position: {line0}");
    assert_eq!(line0["rowIndex"], 1);

    // A flat tree whose mounted slice ends on level-2 items keeps level 1's set size on the tree.
    fn tree_view(_: &(), _: &mut Cx<()>) -> El {
        const ROWS: [(&str, u32, usize, usize); 3] = [("fruits", 1, 1, 2), ("apple", 2, 1, 3), ("banana", 2, 2, 3)];
        col().key("tree").role("tree").label("Food").children(ROWS.iter().map(|&(key, level, pos, size)| {
            crate::el().key(key).role("treeitem").label(key).focusable(true).level(level).position_in_set(pos, size)
                .size(140.0, 20.0).child(text(key))
        }))
    }
    let mut rt = Runtime::new((), tree_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    assert_eq!(find_json(&tree, "tree").unwrap()["setSize"], 2, "level-2 items must not overwrite level-1 setSize");
}

#[test]
fn grid_counts_and_cell_indices_reach_accesskit_json_and_incremental_updates() {
    struct GridState {
        rows: usize,
        cols: usize,
        row_idx: usize,
        col_idx: usize,
    }
    fn view(s: &GridState, _: &mut Cx<GridState>) -> El {
        col().size(400.0, 200.0).child(
            col().key("sheet").role("grid").label("Files")
                .row_count(s.rows)
                .column_count(s.cols)
                .child(
                    row().key("r50k").role("row").row_index(s.row_idx)
                        .child(text("Size").key("col-c").role("gridcell").row_index(s.row_idx).column_index(s.col_idx)),
                ),
        )
    }
    let mut rt = Runtime::new(
        GridState { rows: 100_000, cols: 5, row_idx: 50_000, col_idx: 3 },
        view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    link.activate();
    let mut mirror = AdapterMirror::default();
    mirror.init(link.service(&mut rt, "Window").expect("initial tree"));

    let (_, sheet) = mirror.by_key("sheet").unwrap();
    assert_eq!((sheet.row_count(), sheet.column_count()), (Some(100_000), Some(5)));
    let (_, row_node) = mirror.by_key("r50k").unwrap();
    assert_eq!(row_node.row_index(), Some(49_999), "AccessKit row_index is 0-based");
    let (_, cell_node) = mirror.by_key("col-c").unwrap();
    assert_eq!((cell_node.row_index(), cell_node.column_index()), (Some(49_999), Some(2)), "AccessKit indices are 0-based");

    let json = rt.accessibility_json();
    let sheet_j = find_json(&json, "sheet").unwrap();
    assert_eq!((sheet_j["rowCount"].as_u64(), sheet_j["columnCount"].as_u64()), (Some(100_000), Some(5)));
    let cell_j = find_json(&json, "col-c").unwrap();
    assert_eq!((cell_j["rowIndex"].as_u64(), cell_j["columnIndex"].as_u64()), (Some(50_000), Some(3)), "JSON indices are 1-based");

    // Mutating grid counts and indices updates the sent tree via fingerprint checks.
    rt.update(|s, _| {
        s.rows = 100_001;
        s.cols = 6;
        s.row_idx = 50_001;
        s.col_idx = 4;
    });
    rt.frame(1.0 / 60.0);
    let update = link.service(&mut rt, "Window").expect("grid attributes changed");
    mirror.apply(update);
    let (_, sheet) = mirror.by_key("sheet").unwrap();
    assert_eq!((sheet.row_count(), sheet.column_count()), (Some(100_001), Some(6)));
    let (_, cell_node) = mirror.by_key("col-c").unwrap();
    assert_eq!((cell_node.row_index(), cell_node.column_index()), (Some(50_000), Some(3)));
}

#[test]
fn flat_tree_levelled_items_carry_their_own_level_set_size_and_stay_flat() {
    struct TreeState {
        rows: Vec<(&'static str, u32, usize, usize)>,
        treegrid: bool,
    }
    fn view(s: &TreeState, _: &mut Cx<TreeState>) -> El {
        let tree = col().key("tree").role("tree").label("Food").children(
            s.rows.iter().map(|&(key, level, pos, size)| {
                crate::el().key(key).role("treeitem").label(key).focusable(true)
                    .level(level).position_in_set(pos, size)
                    .size(140.0, 20.0).child(text(key))
            }),
        );
        // Unlevelled list: items must keep size_of_set on the container only.
        let flat_list = col().key("plain-list").role("listbox").label("Colors")
            .child(crate::el().key("red").role("option").label("Red").position_in_set(1, 2).size(100.0, 20.0))
            .child(crate::el().key("blue").role("option").label("Blue").position_in_set(2, 2).size(100.0, 20.0));
        // Levelled tree without explicit position_in_set: items take no size_of_set.
        let uncounted = col().key("uncounted").role("tree").label("Outline")
            .child(crate::el().key("u1").role("treeitem").label("One").level(1).size(100.0, 20.0));
        // Levelled row whose container switches between grid and treegrid tests parent-role invalidation.
        let grid = col().key("maybe-treegrid").role(if s.treegrid { "treegrid" } else { "grid" }).label("Grid")
            .child(row().key("grow").role("row").label("Sub").level(2).position_in_set(1, 4).size(120.0, 20.0));
        col().size(300.0, 400.0).child(tree).child(flat_list).child(uncounted).child(grid)
    }

    let mut rt = Runtime::new(
        TreeState {
            rows: vec![
                ("fruits", 1, 1, 2),
                ("apple", 2, 1, 3),
                ("banana", 2, 2, 3),
                ("cherry", 2, 3, 3),
                ("vegetables", 1, 2, 2),
            ],
            treegrid: false,
        },
        view,
        (300.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    link.activate();
    let mut mirror = AdapterMirror::default();
    mirror.init(link.service(&mut rt, "Window").expect("initial tree"));

    let json = rt.accessibility_json();
    let tree = find_json(&json, "tree").unwrap();
    assert_eq!(tree["setSize"], 2);
    let direct_keys: Vec<&str> = tree["children"].as_array().unwrap().iter()
        .filter_map(|c| c["key"].as_str()).collect();
    assert_eq!(direct_keys, vec!["fruits", "apple", "banana", "cherry", "vegetables"],
        "flat tree items must stay direct children of tree with no synthetic groups");
    for (key, level, pos, size) in [
        ("fruits", 1, 1, 2),
        ("apple", 2, 1, 3),
        ("banana", 2, 2, 3),
        ("cherry", 2, 3, 3),
        ("vegetables", 1, 2, 2),
    ] {
        let item = find_json(&json, key).unwrap();
        assert_eq!((item["level"].as_u64(), item["position"].as_u64(), item["setSize"].as_u64()),
            (Some(level), Some(pos), Some(size)), "{key}: {item}");
        let (_, ak) = mirror.by_key(key).unwrap();
        assert_eq!(ak.size_of_set(), Some(size as usize), "AccessKit node {key} carries its level set size");
    }

    // Unlevelled listbox and uncounted tree leave item size_of_set unset.
    assert_eq!(find_json(&json, "plain-list").unwrap()["setSize"], 2);
    assert!(find_json(&json, "red").unwrap()["setSize"].is_null());
    assert!(find_json(&json, "u1").unwrap()["setSize"].is_null());

    // Plain grid row is not an ordered-set item, so it carries no size_of_set until its container is a treegrid.
    assert!(mirror.by_key("grow").unwrap().1.size_of_set().is_none());
    rt.update(|s, _| {
        s.treegrid = true;
        s.rows[1] = ("apple", 2, 1, 5);
    });
    rt.frame(1.0 / 60.0);
    mirror.apply(link.service(&mut rt, "Window").expect("treegrid and set size changed"));
    assert_eq!(mirror.by_key("grow").unwrap().1.size_of_set(), Some(4));
    assert_eq!(mirror.by_key("apple").unwrap().1.size_of_set(), Some(5));
}

#[test]
fn live_text_updates_a11y_tree_without_commit_and_only_announces_live_regions() {
    struct State {
        clock: crate::LiveText,
        status: crate::LiveText,
        count: crate::LiveText,
        cased: crate::LiveText,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(400.0, 300.0)
            .child(text("00:00").key("clock").live_text(&s.clock))
            .child(
                col().key("live-box").live_region(LiveRegion::Polite).size(300.0, 30.0)
                    .child(text("idle").key("status").live_text(&s.status)),
            )
            .child(
                row().key("tab").role("tab").focusable(true).size(120.0, 30.0)
                    .on_press(|_: &mut State| {})
                    .child(text("0").key("count").live_text(&s.count)),
            )
            .child(text("abc").key("cased").text_case(crate::TextCase::Uppercase).live_text(&s.cased))
    }

    let clock = crate::LiveText::new("00:00");
    let status = crate::LiveText::new("idle");
    let count = crate::LiveText::new("0");
    let cased = crate::LiveText::new("abc");
    let mut rt = Runtime::new(
        State { clock: clock.clone(), status: status.clone(), count: count.clone(), cased: cased.clone() },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let mut link = AccessibilityLink::new();
    link.activate();
    let mut mirror = AdapterMirror::default();
    mirror.init(link.service(&mut rt, "Window").expect("initial tree"));
    assert_eq!(mirror.by_key("clock").unwrap().1.value(), Some("00:00"));
    assert_eq!(mirror.by_key("status").unwrap().1.value(), Some("idle"));
    assert_eq!(mirror.by_key("tab").unwrap().1.label(), Some("0"));
    assert_eq!(mirror.by_key("cased").unwrap().1.value(), Some("abc"));

    let commits = rt.stats.commits;

    // A plain LiveText changing every frame refreshes the tree without a commit and never announces.
    for tick in 1..=5 {
        let next = format!("00:0{tick}");
        clock.set(next.as_str());
        rt.frame(tick as f64 / 60.0);
        assert_eq!(rt.stats.commits, commits, "LiveText::set must not commit");
        let update = link.service(&mut rt, "Window").expect("LiveText update must refresh a11y tree");
        assert!(!rt.core().a11y_changes().structure && !rt.core().a11y_changes().moved);
        let heard = mirror.apply(update);
        assert!(heard.is_empty(), "plain LiveText must not announce: {heard:?}");
        assert_eq!(mirror.by_key("clock").unwrap().1.value(), Some(next.as_str()));
    }

    // Idle frame and equal LiveText::set produce no update.
    rt.frame(6.0 / 60.0);
    assert!(link.service(&mut rt, "Window").is_none(), "idle frame after LiveText must return None");
    assert!(!clock.set("00:05"));
    rt.frame(7.0 / 60.0);
    assert!(link.service(&mut rt, "Window").is_none(), "equal LiveText::set must return None");

    // LiveText inside a LiveRegion::Polite container refreshes and announces once.
    status.set("working for 12s");
    rt.frame(8.0 / 60.0);
    assert_eq!(rt.stats.commits, commits, "live-region LiveText must not commit");
    let update = link.service(&mut rt, "Window").expect("live-region LiveText must emit update");
    let heard = mirror.apply(update);
    assert_eq!(heard, vec![("working for 12s".into(), Live::Polite)]);
    assert_eq!(mirror.by_key("status").unwrap().1.value(), Some("working for 12s"));
    rt.frame(9.0 / 60.0);
    assert!(link.service(&mut rt, "Window").is_none(), "idle frame after live-region update returns None");

    // A control named from a child LiveText refreshes its label without a commit.
    count.set("42");
    rt.frame(10.0 / 60.0);
    assert_eq!(rt.stats.commits, commits);
    let update = link.service(&mut rt, "Window").expect("tab label LiveText must emit update");
    assert!(mirror.apply(update).is_empty());
    assert_eq!(mirror.by_key("tab").unwrap().1.label(), Some("42"));

    // Changing only source casing under TextCase::Uppercase still updates source_text in the tree.
    cased.set("ABC");
    rt.frame(11.0 / 60.0);
    assert_eq!(rt.stats.commits, commits);
    let update = link.service(&mut rt, "Window").expect("cased LiveText must emit update");
    assert!(mirror.apply(update).is_empty());
    assert_eq!(mirror.by_key("cased").unwrap().1.value(), Some("ABC"));
}

#[test]
fn live_range_value_updates_a11y_tree_without_commit_and_survives_a_commit() {
    struct State { done: crate::Live<f32>, label: &'static str }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(400.0, 300.0).child(
            row().key("bar").role("progressbar").label(s.label).size(200.0, 8.0)
                .range_value(0.0, 0.0, 1.0).live_range_value(&s.done),
        )
    }

    let done = crate::Live::new(0.0_f32);
    let mut rt = Runtime::new(State { done: done.clone(), label: "Copying" }, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    link.activate();
    let mut mirror = AdapterMirror::default();
    mirror.init(link.service(&mut rt, "Window").expect("initial tree"));
    let bar = |m: &AdapterMirror| m.by_key("bar").unwrap().1.numeric_value();
    assert_eq!(bar(&mirror), Some(0.0));

    let commits = rt.stats.commits;
    done.set(0.25);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits, commits, "Live::set must not commit");
    mirror.apply(link.service(&mut rt, "Window").expect("a live range value refreshes the tree"));
    assert_eq!(bar(&mirror), Some(0.25));
    assert_eq!(mirror.by_key("bar").unwrap().1.max_numeric_value(), Some(1.0));

    rt.frame(2.0 / 60.0);
    assert!(link.service(&mut rt, "Window").is_none(), "an idle frame sends nothing");

    // A commit that rebuilds the bar keeps the latched number, not the one the view built with.
    rt.update(|s, _| s.label = "Moving");
    rt.frame(3.0 / 60.0);
    assert!(rt.stats.commits > commits);
    mirror.apply(link.service(&mut rt, "Window").expect("the label changed"));
    assert_eq!(mirror.by_key("bar").unwrap().1.label(), Some("Moving"));
    assert_eq!(bar(&mirror), Some(0.25));
}

#[test]
fn virtual_articles_in_log_region_and_feed_report_set_size_and_update_incrementally() {
    struct State {
        role: &'static str,
        count: usize,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(400.0, 240.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(
            col().key("rows").role(s.role).label("Activity").growth(crate::GrowthSpec::default())
                .virtual_rows(s.count, 40.0, |_: &State, i| format!("row-{i}").into(), |_: &State, i| {
                    crate::el().role("article").label(format!("Row {i}")).focusable(true).h(40.0)
                }),
        )
    }

    let mut rt = Runtime::new(State { role: "log", count: 400 }, view, (400.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let mut link = AccessibilityLink::new();
    link.activate();
    let mut mirror = AdapterMirror::default();
    mirror.init(link.service(&mut rt, "Window").expect("initial tree"));

    // 1. Virtual log: log is not an ordered-set container, so each article carries setSize = 400.
    let json = rt.accessibility_json();
    let rows = find_json(&json, "rows").unwrap();
    assert_eq!(rows["role"], "log");
    assert!(rows["setSize"].is_null(), "log must not carry container setSize: {rows}");
    let r0 = find_json(&json, "row-0").unwrap();
    assert_eq!((&r0["role"], r0["position"].as_u64(), r0["setSize"].as_u64()), (&serde_json::json!("article"), Some(1), Some(400)));
    assert_eq!(mirror.by_key("row-0").unwrap().1.size_of_set(), Some(400));
    assert_eq!(mirror.by_key("row-0").unwrap().1.position_in_set(), Some(0));

    // 2. Growing the virtual log refreshes item size_of_set incrementally via fingerprint.
    rt.update(|s, _| s.count = 405);
    rt.frame(2.0 / 60.0);
    mirror.apply(link.service(&mut rt, "Window").expect("count growth updates items"));
    assert_eq!(mirror.by_key("row-0").unwrap().1.size_of_set(), Some(405));

    // 3. Switching to role("region") keeps setSize on each article.
    rt.update(|s, _| s.role = "region");
    rt.frame(3.0 / 60.0);
    mirror.apply(link.service(&mut rt, "Window").expect("role switch to region"));
    let region_json = rt.accessibility_json();
    assert_eq!(find_json(&region_json, "rows").unwrap()["role"], "region");
    assert!(find_json(&region_json, "rows").unwrap()["setSize"].is_null());
    assert_eq!(find_json(&region_json, "row-0").unwrap()["setSize"], 405);

    // 4. Switching to role("feed") promotes the container to an ordered set carrying setSize = 405.
    rt.update(|s, _| s.role = "feed");
    rt.frame(4.0 / 60.0);
    mirror.apply(link.service(&mut rt, "Window").expect("role switch to feed"));
    let feed_json = rt.accessibility_json();
    let feed = find_json(&feed_json, "rows").unwrap();
    assert_eq!(feed["role"], "feed");
    assert_eq!(feed["setSize"], 405);
    assert_eq!(find_json(&feed_json, "row-0").unwrap()["position"], 1);
    assert!(find_json(&feed_json, "row-0").unwrap()["setSize"].is_null(), "feed owns setSize for unlevelled articles");
    assert_eq!(mirror.by_key("rows").unwrap().1.role(), Role::Feed);
    assert_eq!(mirror.by_key("rows").unwrap().1.size_of_set(), Some(405));
    assert_eq!(mirror.by_key("row-0").unwrap().1.size_of_set(), None);

    // 5. Explicit position_in_set overrides virtual_rows count in a log; headings stay uncounted.
    fn mixed_log(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 400.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(
            col().key("mixed").role("log").label("Events").growth(crate::GrowthSpec::default())
                .virtual_rows(10, 30.0, |_: &(), i| format!("m{i}").into(), |_: &(), i| {
                    if i == 0 {
                        text("Today").role("heading").h(30.0)
                    } else {
                        crate::el().role("article").label(format!("Event {i}")).position_in_set(i, 9).h(30.0)
                    }
                }),
        )
    }
    let mut rt2 = Runtime::new((), mixed_log, (300.0, 400.0), Env::new(true, 1.0));
    rt2.frame(0.0);
    rt2.frame(1.0 / 60.0);
    let mj = rt2.accessibility_json();
    assert!(find_json(&mj, "m0").unwrap()["position"].is_null());
    assert!(find_json(&mj, "m0").unwrap()["setSize"].is_null());
    assert_eq!(find_json(&mj, "m1").unwrap()["position"], 1);
    assert_eq!(find_json(&mj, "m1").unwrap()["setSize"], 9);

    // 6. Non-virtual article with explicit position_in_set inside a log keeps its setSize.
    fn static_log(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 200.0).child(
            col().key("slog").role("log").label("Static")
                .child(crate::el().key("a3").role("article").label("Third").position_in_set(3, 10).h(24.0)),
        )
    }
    let mut rt3 = Runtime::new((), static_log, (300.0, 200.0), Env::new(true, 1.0));
    rt3.frame(0.0);
    let sj = rt3.accessibility_json();
    assert!(find_json(&sj, "slog").unwrap()["setSize"].is_null());
    assert_eq!(find_json(&sj, "a3").unwrap()["position"], 3);
    assert_eq!(find_json(&sj, "a3").unwrap()["setSize"], 10);
}

/// A merged cell's spans reach AccessKit (each platform's table-cell span: AX index ranges, UIA
/// GridItem, AT-SPI TableCell) and the JSON, and follow a change.
#[test]
fn a_merged_cells_row_and_column_spans_reach_accesskit_and_follow_changes() {
    struct S {
        rows: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(400.0, 200.0).child(
            col().key("t").role("table").label("Income").row_count(3).column_count(3)
                .child(text("Wages").key("merged").role("cell").row_index(1).column_index(1).row_span(s.rows).column_span(2))
                .child(text("1,200").key("plain").role("cell").row_index(1).column_index(3)),
        )
    }
    let mut rt = Runtime::new(S { rows: 2 }, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    link.activate();
    let mut mirror = AdapterMirror::default();
    mirror.init(link.service(&mut rt, "Window").expect("initial tree"));
    let (_, merged) = mirror.by_key("merged").unwrap();
    assert_eq!((merged.row_span(), merged.column_span()), (Some(2), Some(2)));
    let (_, plain) = mirror.by_key("plain").unwrap();
    assert_eq!((plain.row_span(), plain.column_span()), (None, None), "unset: a single cell");
    let json = rt.accessibility_json();
    let j = find_json(&json, "merged").unwrap();
    assert_eq!((j["rowSpan"].as_u64(), j["columnSpan"].as_u64()), (Some(2), Some(2)));

    rt.update(|s, _| s.rows = 3);
    rt.frame(1.0 / 60.0);
    mirror.apply(link.service(&mut rt, "Window").expect("the span changed"));
    assert_eq!(mirror.by_key("merged").unwrap().1.row_span(), Some(3));
}

fn mount_a11y<S: 'static>(state: S, view: fn(&S, &mut Cx<S>) -> El, size: (f32, f32)) -> (Runtime<S>, AdapterMirror) {
    let mut rt = Runtime::new(state, view, size, Env::new(true, 1.0));
    rt.frame(0.0);
    rt.a11y_activate("Window");
    let mut mirror = AdapterMirror::default();
    mirror.init(rt.a11y_update().unwrap());
    (rt, mirror)
}

#[test]
fn read_only_viewport_clips_without_losing_nodes_or_rebuilding_on_repaint() {
    struct State {
        clip: bool,
        clip_x: f32,
        pan: LiveValue<[f32; 2]>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let viewport = el().absolute(s.clip_x, 20.0).size(100.0, 80.0);
        let mut viewport = if s.clip { viewport.a11y_clip() } else { viewport };
        for (key, x, width) in [("left", 20.0, 40.0), ("right", 120.0, 40.0), ("out", 150.0, 20.0), ("touch", 140.0, 10.0)] {
            viewport = viewport.child(el().absolute(x - s.clip_x, 15.0).size(width, 20.0).live_offset(&s.pan)
                .key(key).role("tab").label(key).focusable(true).on_press(|_: &mut State| {}));
        }
        viewport = viewport
            .child(el().absolute(20.0, 10.0).size(10.0, 0.0).key("rule"))
            .child(el().absolute(60.0, -10.0).size(20.0, 40.0).a11y_clip().child(
                el().absolute(0.0, -10.0).size(20.0, 60.0).key("nested").role("heading").label("Nested"),
            ))
            .child(text("abcdefghijk").absolute(-8.0, 50.0).size(95.0, 22.0).key("text")
                .selectable(true).link(Link::new(0..6, "inline")).on_link(|_: &mut State, _, _| {}))
            .child(text("אבגדהוזחטיכלמנסעפצקרשתאבגדהוזח").dir(crate::Direction::Rtl)
                .absolute(-32.0, 50.0).size(170.0, 22.0).selectable(true).key("rtl"))
            .child(crate::grid(12, 10.0, 16.0, vec![crate::GridRow::new("grid", vec![], crate::tok::type_::BODY).into()])
                .absolute(-8.0, 65.0).size(120.0, 16.0).live_offset(&s.pan).key("grid"));
        if s.clip_x > 40.0 {
            viewport = viewport.child(crate::text_input(&crate::TextEdit::new("lazy field\n".repeat(6000)), crate::tok::type_::BODY)
                .absolute(-8.0, 2.0).size(130.0, 70.0).live_offset(&s.pan).key("long"));
        }
        el().child(viewport).child(el().absolute(180.0, 20.0).size(30.0, 20.0).key("sibling"))
    }
    let pan = LiveValue::new([0.0, 0.0]);
    let (mut rt, mut mirror) = mount_a11y(State { clip: false, clip_x: 40.0, pan: pan.clone() }, view, (250.0, 150.0));
    let ids = ["left", "right", "out", "touch", "sibling"].map(|key| mirror.by_key(key).unwrap().0);
    let [run_id, rtl_id, grid_id] = ["text", "rtl", "grid"].map(|key| mirror.by_key(key).unwrap().1.children()[0]);
    let ltr_x = |node: &Node| node.bounds().unwrap().x0 + f64::from(node.character_positions().unwrap()[0]);
    let original_char_x = ltr_x(&mirror.nodes[&run_id]);
    let original_link = mirror.by_key("inline").unwrap().1.bounds().unwrap();
    let rtl_x = |node: &Node| {
        assert_eq!(node.text_direction(), Some(accesskit::TextDirection::RightToLeft));
        node.character_positions().unwrap().iter().map(|&x| node.bounds().unwrap().x1 - f64::from(x)).collect::<Vec<_>>()
    };
    let original_rtl_x = rtl_x(&mirror.nodes[&rtl_id]);

    rt.update(|s, tx| { s.clip = true; tx.instant(); });
    rt.frame(0.0);
    mirror.apply(rt.a11y_update().unwrap());
    let viewport_id = mirror.parent[&ids[0]];
    assert!(mirror.nodes[&viewport_id].clips_children());
    assert_eq!(mirror.nodes[&viewport_id].bounds(), Some(Rect::new(40.0, 20.0, 140.0, 100.0)));
    assert_eq!(&mirror.nodes[&viewport_id].children()[..4], &ids[..4]);
    for (key, id, bounds) in [
        ("left", ids[0], Some(Rect::new(40.0, 35.0, 60.0, 55.0))),
        ("right", ids[1], Some(Rect::new(120.0, 35.0, 140.0, 55.0))),
        ("out", ids[2], None),
        ("touch", ids[3], None),
    ] {
        let (current_id, node) = mirror.by_key(key).unwrap();
        assert_eq!((current_id, node.label(), node.bounds()), (id, Some(key), bounds), "{key}");
        assert!(node.supports_action(Action::Click) && node.supports_action(Action::Focus));
        assert_no_scroll_actions(node);
    }
    assert_no_scroll_actions(&mirror.nodes[&viewport_id]);
    assert_eq!(mirror.by_key("nested").unwrap().1.bounds(), Some(Rect::new(100.0, 20.0, 120.0, 50.0)));
    assert_eq!(mirror.by_key("rule").unwrap().1.bounds(), Some(Rect::new(60.0, 30.0, 70.0, 30.0)));
    assert_eq!(mirror.nodes[&run_id].bounds().unwrap().x0, 40.0);
    assert_eq!(ltr_x(&mirror.nodes[&run_id]), original_char_x);
    assert!(original_link.x0 < 40.0);
    assert_eq!(mirror.by_key("inline").unwrap().1.bounds().unwrap().x0, 40.0);
    let rtl = &mirror.nodes[&rtl_id];
    assert_eq!(rtl.bounds().map(|r| (r.x0, r.x1)), Some((40.0, 140.0)));
    let clipped_x = rtl_x(rtl);
    assert!(clipped_x.len() == original_rtl_x.len()
        && clipped_x.iter().zip(original_rtl_x).all(|(x, original)| (x - original).abs() < 1e-4));
    assert_eq!(mirror.nodes[&grid_id].bounds(), Some(Rect::new(40.0, 85.0, 140.0, 100.0)));

    let paints = rt.paint_count();
    rt.frame(0.0);
    assert!(rt.paint_count() > paints);
    assert!(rt.a11y_update().is_none(), "an unchanged repaint must skip the whole tree walk");

    rt.update(|s, tx| { s.clip_x = 50.0; tx.instant(); });
    rt.frame(0.0);
    mirror.apply(rt.a11y_update().unwrap());
    assert_eq!(mirror.by_key("left").unwrap().1.bounds().unwrap().x0, 50.0);

    // Shape one waiting paragraph without painting or changing the clip, as a lazy-fill-only turn.
    use crate::text::TextLayout::Paragraphs;
    let i = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("long")).unwrap();
    let spec = rt.tree.nodes[i].text.clone().unwrap();
    let Paragraphs(waiting) = rt.text.layout_text(&spec.as_text_input(1.0, true), true, 1.0, Some(120.0), parley::Alignment::Start, None)
        else { panic!("expected paragraph layout") };
    rt.core_mut().tree.nodes[i].text_layout = Some(Paragraphs(waiting.clone()));
    mirror.apply(rt.a11y_update().unwrap());
    let (filled, _) = rt.text.fill_paragraphs(&waiting, std::time::Duration::ZERO, (0.0, 100.0), f32::INFINITY).unwrap();
    assert!(filled.waiting());
    rt.core_mut().tree.nodes[i].text_layout = Some(Paragraphs(filled));
    let delta = rt.a11y_update().expect("lazy fill changes long-field lines");
    assert!(delta.nodes.iter().any(|(_, n)| n.class_name() == Some(super::tree::LINE_CLASS) && n.bounds().is_some_and(|b| b.x0 == 50.0)));
    mirror.apply(delta);

    let commits = rt.stats.commits;
    for (offset, expected) in [(-45.0, Some(Rect::new(105.0, 35.0, 125.0, 55.0))), (-130.0, None)] {
        pan.set([offset, 0.0]);
        rt.frame(0.0);
        assert_eq!(rt.stats.commits, commits, "live movement must exercise paint-only invalidation");
        let delta = rt.a11y_update().expect("move clipped children without committing");
        assert!(delta.nodes.iter().any(|(id, node)| *id == ids[2] && node.bounds() == expected));
        mirror.apply(delta);
    }
    assert_eq!(["left", "sibling"].map(|key| mirror.by_key(key).unwrap().0), [ids[0], ids[4]]);
}

fn assert_no_scroll_actions(node: &Node) {
    for action in [Action::ScrollUp, Action::ScrollDown, Action::ScrollLeft, Action::ScrollRight,
        Action::ScrollIntoView, Action::ScrollToPoint, Action::SetScrollOffset]
    {
        assert!(!node.supports_action(action), "{action:?} on {:?}", node.author_id());
    }
}

#[test]
fn read_only_scroll_metadata_is_exact_and_passive() {
    fn view(offset: &f64, _: &mut Cx<f64>) -> El {
        col().child(el().key("agents").role("complementary").label("Agents").a11y_scroll_y(*offset, -1.25, 100.5)
            .child(el().key("agent").role("button").focusable(true).on_press(|_: &mut f64| {})))
            .child(el().key("nonfinite").a11y_scroll_y(f64::NAN, 0.0, 1.0))
            .child(el().key("inverted").a11y_scroll_y(0.0, 5.0, 4.0))
            .child(el().key("native").size(40.0, 40.0).scroll(ScrollSpec { stick_bottom: false })
                .a11y_scroll_y(99.0, -1.0, 999.0).child(el().size(40.0, 100.0)))
    }
    let (mut rt, mirror) = mount_a11y(12.75, view, (120.0, 120.0));
    let (id, node) = mirror.by_key("agents").unwrap();
    let scroll_y = |node: &Node| (node.scroll_y(), node.scroll_y_min(), node.scroll_y_max());
    assert_eq!(scroll_y(node), (Some(12.75), Some(-1.25), Some(100.5)));
    assert!(node.transform().is_none() && !node.clips_children());
    assert_no_scroll_actions(node);
    assert_no_scroll_actions(mirror.by_key("agent").unwrap().1);
    for key in ["nonfinite", "inverted"] {
        assert_eq!(scroll_y(mirror.by_key(key).unwrap().1), (None, None, None));
    }
    let (_, native) = mirror.by_key("native").unwrap();
    assert_eq!(scroll_y(native), (Some(0.0), Some(0.0), Some(60.0)));
    assert!(native.supports_action(Action::SetScrollOffset));
    assert!(!rt.a11y_action(&ActionRequest { action: Action::SetScrollOffset, target_tree: TreeId::ROOT,
        target_node: id, data: Some(ActionData::SetScrollOffset(Point { x: 0.0, y: 30.0 })) }));

    rt.update(|offset, _| *offset = 25.5);
    rt.frame(0.0);
    let delta = rt.a11y_update().unwrap();
    assert!(delta.nodes.iter().any(|(key, node)| *key == id && scroll_y(node) == (Some(25.5), Some(-1.25), Some(100.5))));
}

#[test]
fn read_only_selection_and_expansion_have_explicit_false_without_actions() {
    fn view(state: &(bool, bool), _: &mut Cx<(bool, bool)>) -> El {
        let control = |key, role| el().size(36.0, 20.0).key(key).role(role).label(key)
            .focusable(true).on_press(|_: &mut (bool, bool)| {});
        col().child(row().role("tablist").child(control("tab", "tab").a11y_selected(state.0))
            .child(control("other", "tab").a11y_selected(!state.0)).child(control("unset-tab", "tab")))
            .child(control("pane", "button").a11y_expanded(state.1))
            .child(control("other-pane", "button").a11y_expanded(!state.1))
            .child(control("unset-pane", "button"))
            .child(control("filter", "button").a11y_selected(state.0))
            .child(control("interactive", "button").expanded(true).a11y_expanded(false))
    }
    let (mut rt, mirror) = mount_a11y((true, true), view, (150.0, 150.0));
    for (key, selected, expanded) in [
        ("tab", Some(true), None), ("other", Some(false), None), ("unset-tab", None, None),
        ("pane", None, Some(true)), ("other-pane", None, Some(false)), ("unset-pane", None, None),
        ("filter", Some(true), None),
    ] {
        let (_, node) = mirror.by_key(key).unwrap();
        assert_eq!((node.is_selected(), node.is_expanded()), (selected, expanded), "{key}");
        assert!(node.supports_action(Action::Click) && node.supports_action(Action::Focus), "{key}");
        assert!(!node.supports_action(Action::Expand) && !node.supports_action(Action::Collapse), "{key}");
    }
    let (_, interactive) = mirror.by_key("interactive").unwrap();
    assert_eq!(interactive.is_expanded(), Some(true));
    assert!(interactive.supports_action(Action::Collapse) && !interactive.supports_action(Action::Expand));

    for (key, selection_only) in [("tab", true), ("pane", false)] {
        let id = mirror.by_key(key).unwrap().0;
        rt.update(|s, _| if selection_only { s.0 = false; } else { s.1 = false; });
        rt.frame(0.0);
        let delta = rt.a11y_update().unwrap();
        let node = &delta.nodes.iter().find(|(key, _)| *key == id).unwrap().1;
        assert_eq!(if selection_only { node.is_selected() } else { node.is_expanded() }, Some(false));
        if selection_only {
            assert!(delta.nodes.iter().any(|(_, n)| n.author_id() == Some("filter") && n.is_selected() == Some(false)));
        }
    }
}

#[test]
fn proxy_a11y_follows_link_activation_and_surface_lifetime() {
    let mut rt = Runtime::new((), |_, cx| {
        let root = col().size(200.0, 120.0);
        if cx.a11y_active() {
            root.child(el().key("proxy").role("button").label("Proxy").size(40.0, 20.0))
        } else {
            root
        }
    }, (200.0, 120.0), Env::new(true, 1.0));
    let mut first = AccessibilityLink::new();
    rt.frame(0.0);
    assert!(rt.find("proxy").is_none());
    assert!(first.service(&mut rt, "Window").is_none());

    first.activate();
    assert!(first.receive_core(rt.core_mut(), "Window"), "warm activation must request a frame");
    assert!(rt.stale(), "activation leaves the view dirty until it draws");
    assert!(!first.receive_core(rt.core_mut(), "Window"), "an undrawn surface must go idle");
    assert!(first.service(&mut rt, "Window").is_none(), "the old view is not an initial tree");
    rt.frame(0.0);
    let first_tree = first.service(&mut rt, "Window").expect("first active tree");
    assert!(first_tree.tree.is_some());
    assert!(first_tree.nodes.iter().any(|(_, n)| n.author_id() == Some("proxy")));
    rt.invalidate();
    rt.frame(0.0);
    assert!(rt.find("proxy").is_some(), "an active link stays active");

    accesskit::DeactivationHandler::deactivate_accessibility(&mut super::Deactivation(first.shared.clone()));
    assert!(first.receive_core(rt.core_mut(), "Window"), "disable must unmount the view");
    assert!(!first.receive_core(rt.core_mut(), "Window"), "an undrawn surface must go idle after disable");
    rt.frame(0.0);
    assert!(rt.find("proxy").is_none());
    assert!(first.service(&mut rt, "Window").is_none());

    first.activate();
    first.service(&mut rt, "Window");
    rt.frame(0.0);
    assert!(first.service(&mut rt, "Window").unwrap().tree.is_some());
    drop(first);
    let mut next = AccessibilityLink::new();
    assert!(next.service(&mut rt, "Window").is_none());
    rt.frame(0.0);
    assert!(rt.find("proxy").is_none(), "a reopened surface has a new link");
}

#[test]
fn proxy_a11y_focus_modal_and_bounds_follow_incremental_updates() {
    fn view(phase: &u8, _: &mut Cx<u8>) -> El {
        let copy = el().role("button").key("copy").label("Copy").size(60.0, 20.0)
            .a11y_actions(&[Action::Click]);
        let dialog = col().role("dialog").key("inbox").label("Inbox").a11y_modal()
            .on_a11y_action(|_: &mut u8, _, _, _| true)
            .child(if matches!(*phase, 0 | 3) { copy.a11y_focused() } else { copy.a11y_omit_bounds() })
            .child(if *phase == 1 {
                el().key("next").label("Next").role("button").size(60.0, 20.0).a11y_focused()
            } else {
                el()
            });
        col().child(el().key("native").role("button").label("Native").focusable(true).size(60.0, 20.0))
            .child(dialog)
            .children((*phase == 3).then(|| col().key("sheet").role("dialog").modal_trap()
                .child(el().key("confirm").label("Confirm").role("button").size(60.0, 20.0).focusable(true))))
    }
    let (mut rt, mut mirror) = mount_a11y(0, view, (200.0, 120.0));
    let (copy, n) = mirror.by_key("copy").unwrap();
    assert!(n.bounds().is_some());
    assert!(mirror.by_key("inbox").unwrap().1.is_modal());
    assert_eq!(rt.accessibility_tree().focus, copy);

    rt.update(|phase, tx| {
        *phase = 1;
        tx.focus("native", false);
    });
    rt.frame(0.0);
    let delta = rt.a11y_update().unwrap();
    let focus = delta.focus;
    mirror.apply(delta);
    let (same_copy, n) = mirror.by_key("copy").unwrap();
    assert_eq!(same_copy, copy);
    assert_eq!(n.bounds(), None);
    assert!(n.supports_action(Action::Click));
    assert_eq!(focus, mirror.by_key("next").unwrap().0);
    assert_eq!(rt.accessibility_tree().focus, focus);
    assert_eq!(rt.presented_focus_key(), Some("native"));

    rt.update(|phase, _| *phase = 2);
    rt.frame(0.0);
    assert_eq!(rt.a11y_update().unwrap().focus, mirror.by_key("native").unwrap().0);

    rt.update(|phase, _| *phase = 3);
    rt.frame(0.0);
    let delta = rt.a11y_update().unwrap();
    let focus = delta.focus;
    mirror.apply(delta);
    assert!(mirror.by_key("copy").is_none());
    assert_eq!(focus, mirror.by_key("confirm").unwrap().0);
}
