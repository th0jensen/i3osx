use crate::config::{PersistentSplitNode, PersistentWindowKey};
use crate::model::*;
use crate::native::*;

use std::collections::HashSet;

pub(crate) fn persistent_split_node(node: &SplitNode) -> PersistentSplitNode {
    match node {
        SplitNode::Leaf(key) => PersistentSplitNode::Leaf(key.persistent()),
        SplitNode::Split {
            orientation,
            children,
        } => PersistentSplitNode::Split {
            orientation: *orientation,
            children: children.iter().map(persistent_split_node).collect(),
        },
    }
}

pub(crate) fn runtime_split_node(
    node: &PersistentSplitNode,
    windows: &[ManagedWindow],
) -> Option<SplitNode> {
    match node {
        PersistentSplitNode::Leaf(key) => windows
            .iter()
            .find(|window| key.matches_runtime(&window.key()))
            .map(|window| SplitNode::Leaf(window.key())),
        PersistentSplitNode::Split {
            orientation,
            children,
        } => {
            let children: Vec<SplitNode> = children
                .iter()
                .filter_map(|child| runtime_split_node(child, windows))
                .collect();
            match children.len() {
                0 => None,
                1 => children.into_iter().next(),
                _ => Some(SplitNode::Split {
                    orientation: *orientation,
                    children,
                }),
            }
        }
    }
}

pub(crate) fn merge_split_roots(
    existing: Option<SplitNode>,
    extra: SplitNode,
) -> Option<SplitNode> {
    match existing {
        None => Some(extra),
        Some(existing) => Some(SplitNode::Split {
            orientation: SplitOrientation::Vertical,
            children: vec![existing, extra],
        }),
    }
}

fn split_restack_order(
    windows: &[WindowKey],
    split_keys: &HashSet<WindowKey>,
    focused: Option<&WindowKey>,
) -> Vec<WindowKey> {
    let mut order: Vec<WindowKey> = windows
        .iter()
        .filter(|key| split_keys.contains(*key) && focused != Some(*key))
        .cloned()
        .collect();
    if let Some(focused) = focused.filter(|key| split_keys.contains(*key)) {
        order.push(focused.clone());
    }
    order
}

pub(crate) unsafe fn raise_split_windows(
    windows: &[ManagedWindow],
    keys: &HashSet<WindowKey>,
    focused: Option<&ManagedWindow>,
) {
    let window_keys: Vec<WindowKey> = windows.iter().map(ManagedWindow::key).collect();
    let focused_key = focused.map(ManagedWindow::key);
    for key in split_restack_order(&window_keys, keys, focused_key.as_ref()) {
        if let Some(window) = windows.iter().find(|window| window.key() == key) {
            let _ = AXUIElementPerformAction(window.element, ax_string("AXRaise"));
        }
    }
}

pub(crate) fn split_tree_keys(node: &SplitNode) -> HashSet<WindowKey> {
    let mut keys = HashSet::new();
    collect_split_tree_keys(node, &mut keys);
    keys
}

pub(crate) fn split_tree_leaf_keys(node: &SplitNode) -> Vec<WindowKey> {
    let mut keys = Vec::new();
    collect_split_tree_leaf_keys(node, &mut keys);
    keys
}

pub(crate) fn focus_sequence_for_group(
    group: &[usize],
    windows: &[ManagedWindow],
    root: Option<&SplitNode>,
) -> Vec<usize> {
    let Some(root) = root else {
        return group.to_vec();
    };
    let split_keys = split_tree_keys(root);
    let split_leaves = split_tree_leaf_keys(root);
    let master_key = split_leaves.first().cloned();
    let mut sequence = Vec::new();

    for &index in group {
        let key = windows[index].key();
        if Some(key.clone()) == master_key {
            for leaf_key in &split_leaves {
                if let Some(leaf_index) =
                    windows.iter().position(|window| window.key() == *leaf_key)
                {
                    sequence.push(leaf_index);
                }
            }
        } else if !split_keys.contains(&key) {
            sequence.push(index);
        }
    }

    sequence
}

pub(crate) fn base_sequence_for_group(
    group: &[usize],
    windows: &[ManagedWindow],
    root: Option<&SplitNode>,
) -> Vec<usize> {
    let Some(root) = root else {
        return group.to_vec();
    };
    let split_keys = split_tree_keys(root);
    let master_key = split_tree_leaf_keys(root).first().cloned();

    group
        .iter()
        .copied()
        .filter(|&index| {
            let key = windows[index].key();
            !split_keys.contains(&key) || Some(key) == master_key
        })
        .collect()
}

pub(crate) fn swap_leaf_keys(node: &mut SplitNode, a: &WindowKey, b: &WindowKey) {
    match node {
        SplitNode::Leaf(key) if key == a => *key = b.clone(),
        SplitNode::Leaf(key) if key == b => *key = a.clone(),
        SplitNode::Leaf(_) => {}
        SplitNode::Split { children, .. } => {
            for child in children {
                swap_leaf_keys(child, a, b);
            }
        }
    }
}

pub(crate) fn replace_key_in_split_node(
    node: &mut SplitNode,
    previous: &WindowKey,
    current: &WindowKey,
) {
    match node {
        SplitNode::Leaf(key) if key == previous => *key = current.clone(),
        SplitNode::Leaf(_) => {}
        SplitNode::Split { children, .. } => {
            for child in children {
                replace_key_in_split_node(child, previous, current);
            }
        }
    }
}

pub(crate) fn replace_key_in_persistent_split_node(
    node: &mut PersistentSplitNode,
    previous: &PersistentWindowKey,
    current: &PersistentWindowKey,
) {
    match node {
        PersistentSplitNode::Leaf(key) if key == previous => *key = current.clone(),
        PersistentSplitNode::Leaf(_) => {}
        PersistentSplitNode::Split { children, .. } => {
            for child in children {
                replace_key_in_persistent_split_node(child, previous, current);
            }
        }
    }
}

pub(crate) fn collect_split_tree_leaf_keys(node: &SplitNode, keys: &mut Vec<WindowKey>) {
    match node {
        SplitNode::Leaf(key) => keys.push(key.clone()),
        SplitNode::Split { children, .. } => {
            for child in children {
                collect_split_tree_leaf_keys(child, keys);
            }
        }
    }
}

pub(crate) fn decorated_tab_title(
    window: &ManagedWindow,
    pending_split: Option<&PendingSplit>,
) -> String {
    decorated_tab_title_for(&window.key(), &window.title, pending_split)
}

fn decorated_tab_title_for(
    window_key: &WindowKey,
    window_title: &str,
    pending_split: Option<&PendingSplit>,
) -> String {
    if let Some(pending) = pending_split.filter(|pending| pending.anchor == *window_key) {
        let orientation_char = match pending.orientation {
            SplitOrientation::Horizontal => 'H',
            SplitOrientation::Vertical => 'V',
        };
        format!("{orientation_char}[{window_title}]")
    } else {
        window_title.to_string()
    }
}

pub(crate) fn split_tree_title(root: &SplitNode, windows: &[ManagedWindow]) -> String {
    let orientation_char = match root {
        SplitNode::Leaf(_) => return String::new(),
        SplitNode::Split { orientation, .. } => match orientation {
            SplitOrientation::Horizontal => 'H',
            SplitOrientation::Vertical => 'V',
        },
    };

    let leaf_keys = split_tree_leaf_keys(root);
    let titles: Vec<String> = leaf_keys
        .iter()
        .map(|key| {
            windows
                .iter()
                .find(|w| w.key() == *key)
                .map(|w| w.title.clone())
                .unwrap_or_else(|| key.title.clone())
        })
        .collect();

    format!("{orientation_char}[{}]", titles.join(" "))
}

pub(crate) fn collect_split_tree_keys(node: &SplitNode, keys: &mut HashSet<WindowKey>) {
    match node {
        SplitNode::Leaf(key) => {
            keys.insert(key.clone());
        }
        SplitNode::Split { children, .. } => {
            for child in children {
                collect_split_tree_keys(child, keys);
            }
        }
    }
}

pub(crate) fn prune_split_root(
    node: SplitNode,
    valid_keys: &HashSet<WindowKey>,
) -> Option<SplitNode> {
    prune_split_tree(node, valid_keys).filter(|root| split_tree_leaf_keys(root).len() >= 2)
}

pub(crate) fn prune_split_tree(
    node: SplitNode,
    valid_keys: &HashSet<WindowKey>,
) -> Option<SplitNode> {
    match node {
        SplitNode::Leaf(key) => valid_keys.contains(&key).then_some(SplitNode::Leaf(key)),
        SplitNode::Split {
            orientation,
            children,
        } => {
            let mut children: Vec<SplitNode> = children
                .into_iter()
                .filter_map(|child| prune_split_tree(child, valid_keys))
                .collect();
            match children.len() {
                0 => None,
                1 => Some(children.remove(0)),
                _ => Some(SplitNode::Split {
                    orientation,
                    children,
                }),
            }
        }
    }
}

pub(crate) fn insert_split_delta(
    root: Option<SplitNode>,
    anchor: WindowKey,
    focused: WindowKey,
    orientation: SplitOrientation,
) -> SplitNode {
    let Some(root) = root else {
        return split_pair(
            SplitNode::Leaf(anchor),
            SplitNode::Leaf(focused),
            orientation,
        );
    };

    let root_keys = split_tree_keys(&root);
    if !root_keys.contains(&anchor) && root_keys.contains(&focused) {
        return wrap_split_with_anchor(anchor, root, orientation);
    }

    let (remaining, inserted) = if root_keys.contains(&focused) {
        extract_movable_subtree(root, &focused, &anchor)
    } else {
        (Some(root), Some(SplitNode::Leaf(focused)))
    };
    let inserted = inserted.expect("focused split member should be extractable");

    match remaining {
        None => split_pair(SplitNode::Leaf(anchor), inserted, orientation),
        Some(remaining) if split_tree_keys(&remaining).contains(&anchor) => {
            insert_split_relative(remaining, &anchor, inserted, orientation)
        }
        Some(remaining) => SplitNode::Split {
            orientation,
            children: vec![
                remaining,
                split_pair(SplitNode::Leaf(anchor), inserted, orientation),
            ],
        },
    }
}

pub(crate) fn wrap_split_with_anchor(
    anchor: WindowKey,
    existing: SplitNode,
    orientation: SplitOrientation,
) -> SplitNode {
    split_pair(SplitNode::Leaf(anchor), existing, orientation)
}

fn split_pair(anchor: SplitNode, inserted: SplitNode, orientation: SplitOrientation) -> SplitNode {
    SplitNode::Split {
        orientation,
        children: vec![anchor, inserted],
    }
}

fn first_split_leaf(node: &SplitNode) -> Option<&WindowKey> {
    match node {
        SplitNode::Leaf(key) => Some(key),
        SplitNode::Split { children, .. } => children.first().and_then(first_split_leaf),
    }
}

fn extract_movable_subtree(
    node: SplitNode,
    focused: &WindowKey,
    anchor: &WindowKey,
) -> (Option<SplitNode>, Option<SplitNode>) {
    let keys = split_tree_keys(&node);
    if first_split_leaf(&node) == Some(focused) && !keys.contains(anchor) {
        return (None, Some(node));
    }

    match node {
        SplitNode::Leaf(key) if &key == focused => (None, Some(SplitNode::Leaf(key))),
        SplitNode::Leaf(key) => (Some(SplitNode::Leaf(key)), None),
        SplitNode::Split {
            orientation,
            children,
        } => {
            let mut remaining = Vec::with_capacity(children.len());
            let mut extracted = None;
            for child in children {
                if extracted.is_none() && split_tree_keys(&child).contains(focused) {
                    let (child_remaining, child_extracted) =
                        extract_movable_subtree(child, focused, anchor);
                    if let Some(child) = child_remaining {
                        remaining.push(child);
                    }
                    extracted = child_extracted;
                } else {
                    remaining.push(child);
                }
            }

            let remaining = match remaining.len() {
                0 => None,
                1 => remaining.into_iter().next(),
                _ => Some(SplitNode::Split {
                    orientation,
                    children: remaining,
                }),
            };
            (remaining, extracted)
        }
    }
}

pub(crate) fn insert_split_relative(
    node: SplitNode,
    anchor: &WindowKey,
    inserted: SplitNode,
    orientation: SplitOrientation,
) -> SplitNode {
    match node {
        SplitNode::Leaf(key) if &key == anchor => {
            split_pair(SplitNode::Leaf(key), inserted, orientation)
        }
        SplitNode::Leaf(key) => SplitNode::Leaf(key),
        SplitNode::Split {
            orientation: existing_orientation,
            mut children,
        } => {
            for child in &mut children {
                if split_tree_keys(child).contains(anchor) {
                    let replacement =
                        insert_split_relative(child.clone(), anchor, inserted, orientation);
                    *child = replacement;
                    return SplitNode::Split {
                        orientation: existing_orientation,
                        children,
                    };
                }
            }
            SplitNode::Split {
                orientation: existing_orientation,
                children,
            }
        }
    }
}

pub(crate) fn layout_split_node(
    node: &SplitNode,
    frame: Frame,
    placements: &mut Vec<(WindowKey, Frame)>,
) {
    match node {
        SplitNode::Leaf(key) => placements.push((key.clone(), frame)),
        SplitNode::Split {
            orientation,
            children,
        } => {
            if children.is_empty() {
                return;
            }
            let count = children.len() as f64;
            for (index, child) in children.iter().enumerate() {
                let index = index as f64;
                let child_frame = match orientation {
                    SplitOrientation::Vertical => Frame {
                        x: frame.x + frame.width * index / count,
                        y: frame.y,
                        width: frame.width / count,
                        height: frame.height,
                    },
                    SplitOrientation::Horizontal => Frame {
                        x: frame.x,
                        y: frame.y + frame.height * index / count,
                        width: frame.width,
                        height: frame.height / count,
                    },
                };
                layout_split_node(child, child_frame, placements);
            }
        }
    }
}

pub(crate) fn active_split_placements(
    node: &SplitNode,
    frame: Frame,
    active: bool,
) -> Vec<(WindowKey, Frame)> {
    if !active {
        return Vec::new();
    }

    let mut placements = Vec::new();
    layout_split_node(node, frame, &mut placements);
    placements
}

pub(crate) fn frame_with_bottom_padding(frame: Frame, bottom_padding: f64) -> Frame {
    let bottom_padding = if bottom_padding.is_finite() {
        bottom_padding.max(0.0)
    } else {
        0.0
    };
    let minimum_height = TAB_HEIGHT + 80.0;

    Frame {
        height: (frame.height - bottom_padding).max(minimum_height),
        ..frame
    }
}

pub(crate) fn content_frame_below_tabs(outer: Frame, tab_rows: u8) -> Frame {
    let reserved = TAB_HEIGHT * f64::from(tab_rows);
    Frame {
        x: outer.x,
        y: outer.y + reserved,
        width: outer.width,
        height: (outer.height - reserved).max(80.0),
    }
}

#[cfg(test)]
mod split_insertion_tests {
    use super::*;

    fn key(id: u32) -> WindowKey {
        WindowKey {
            pid: 1,
            bundle_id: Some("test.app".to_string()),
            window_id: Some(id),
            title: format!("Window {id}"),
        }
    }

    fn split(orientation: SplitOrientation, children: Vec<SplitNode>) -> SplitNode {
        SplitNode::Split {
            orientation,
            children,
        }
    }

    #[test]
    fn split_restack_only_orders_split_windows_and_keeps_focus_on_top() {
        let windows = vec![key(1), key(2), key(3)];
        let split_keys = HashSet::from([key(1), key(2)]);

        assert_eq!(
            split_restack_order(&windows, &split_keys, Some(&key(1))),
            vec![key(2), key(1)]
        );
    }

    #[test]
    fn closing_the_penultimate_split_window_untangles_the_root() {
        let root = split(
            SplitOrientation::Vertical,
            vec![SplitNode::Leaf(key(1)), SplitNode::Leaf(key(2))],
        );
        let remaining = HashSet::from([key(1)]);

        assert!(prune_split_root(root, &remaining).is_none());

        let outer = Frame {
            x: 0.0,
            y: 0.0,
            width: 1200.0,
            height: 800.0,
        };
        let formerly_split = content_frame_below_tabs(outer, 2);
        let untangled = content_frame_below_tabs(outer, 1);
        assert_eq!(untangled.y, formerly_split.y - TAB_HEIGHT);
        assert_eq!(untangled.height, formerly_split.height + TAB_HEIGHT);
    }

    #[test]
    fn adds_a_window_relative_to_a_leaf_inside_an_existing_split() {
        let root = split(
            SplitOrientation::Vertical,
            vec![SplitNode::Leaf(key(1)), SplitNode::Leaf(key(2))],
        );
        let result = insert_split_delta(Some(root), key(2), key(3), SplitOrientation::Horizontal);

        let SplitNode::Split { children, .. } = result else {
            panic!("expected existing split root");
        };
        assert!(matches!(
            children[1],
            SplitNode::Split {
                orientation: SplitOrientation::Horizontal,
                ..
            }
        ));
        assert_eq!(split_tree_leaf_keys(&children[1]), vec![key(2), key(3)]);
    }

    #[test]
    fn moves_an_existing_split_beside_an_outside_anchor() {
        let existing = split(
            SplitOrientation::Horizontal,
            vec![SplitNode::Leaf(key(1)), SplitNode::Leaf(key(2))],
        );
        let result = insert_split_delta(Some(existing), key(3), key(1), SplitOrientation::Vertical);

        let SplitNode::Split {
            orientation,
            children,
        } = result
        else {
            panic!("expected new outer split");
        };
        assert_eq!(orientation, SplitOrientation::Vertical);
        assert_eq!(split_tree_leaf_keys(&children[0]), vec![key(3)]);
        assert_eq!(split_tree_leaf_keys(&children[1]), vec![key(1), key(2)]);
    }

    #[test]
    fn entering_a_non_master_member_preserves_the_existing_split() {
        let existing = split(
            SplitOrientation::Vertical,
            vec![SplitNode::Leaf(key(1)), SplitNode::Leaf(key(2))],
        );
        let result =
            insert_split_delta(Some(existing), key(3), key(2), SplitOrientation::Horizontal);

        let SplitNode::Split {
            orientation,
            children,
        } = result
        else {
            panic!("expected new outer split");
        };
        assert_eq!(orientation, SplitOrientation::Horizontal);
        assert_eq!(split_tree_leaf_keys(&children[0]), vec![key(3)]);
        assert!(matches!(
            children[1],
            SplitNode::Split {
                orientation: SplitOrientation::Vertical,
                ..
            }
        ));
        assert_eq!(split_tree_leaf_keys(&children[1]), vec![key(1), key(2)]);
    }

    #[test]
    fn moves_a_nested_subtree_relative_to_the_active_anchor() {
        let nested = split(
            SplitOrientation::Horizontal,
            vec![SplitNode::Leaf(key(2)), SplitNode::Leaf(key(3))],
        );
        let root = split(
            SplitOrientation::Vertical,
            vec![SplitNode::Leaf(key(1)), nested],
        );
        let result = insert_split_delta(Some(root), key(1), key(2), SplitOrientation::Horizontal);

        let SplitNode::Split {
            orientation,
            children,
        } = result
        else {
            panic!("expected replacement split");
        };
        assert_eq!(orientation, SplitOrientation::Horizontal);
        assert_eq!(split_tree_leaf_keys(&children[0]), vec![key(1)]);
        assert_eq!(split_tree_leaf_keys(&children[1]), vec![key(2), key(3)]);
    }

    #[test]
    fn bottom_padding_reserves_space_without_moving_the_tab_bar() {
        let screen = Frame {
            x: -1920.0,
            y: 24.0,
            width: 1920.0,
            height: 1056.0,
        };

        let padded = frame_with_bottom_padding(screen, 28.0);
        assert_eq!(padded.x, screen.x);
        assert_eq!(padded.y, screen.y);
        assert_eq!(padded.width, screen.width);
        assert_eq!(padded.height, 1028.0);
        assert_eq!(
            frame_with_bottom_padding(screen, -10.0).height,
            screen.height
        );
        assert_eq!(
            frame_with_bottom_padding(screen, -10.0).height,
            screen.height
        );
        assert_eq!(
            frame_with_bottom_padding(screen, f64::NAN).height,
            screen.height
        );
    }

    #[test]
    fn excessive_bottom_padding_preserves_minimum_managed_height() {
        let screen = Frame {
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 600.0,
        };

        assert_eq!(
            frame_with_bottom_padding(screen, 10_000.0).height,
            TAB_HEIGHT + 80.0
        );
    }

    #[test]
    fn pending_split_shows_orientation_prefix_on_first_render() {
        let anchor = key(1);
        let pending = PendingSplit {
            anchor: anchor.clone(),
            orientation: SplitOrientation::Vertical,
        };

        let title = decorated_tab_title_for(&anchor, "Window 1", Some(&pending));

        assert_eq!(title, "V[Window 1]");
        assert_eq!(
            decorated_tab_title_for(&key(2), "Window 2", Some(&pending)),
            "Window 2"
        );
    }

    #[test]
    fn inactive_split_members_receive_no_layout_placements() {
        let root = split(
            SplitOrientation::Vertical,
            vec![SplitNode::Leaf(key(1)), SplitNode::Leaf(key(2))],
        );
        let outer = Frame {
            x: 0.0,
            y: 25.0,
            width: 1200.0,
            height: 800.0,
        };
        let split_content = content_frame_below_tabs(outer, 2);

        assert!(active_split_placements(&root, split_content, false).is_empty());
        let reactivated = active_split_placements(&root, split_content, true);
        assert_eq!(reactivated.len(), 2);
        assert_eq!(reactivated[0].1.y, outer.y + TAB_HEIGHT * 2.0);
        assert_eq!(reactivated[0].1.height, outer.height - TAB_HEIGHT * 2.0);
    }
}
