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
            weights,
        } => PersistentSplitNode::Split {
            orientation: *orientation,
            children: children.iter().map(persistent_split_node).collect(),
            weights: Some(weights.clone()),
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
            weights,
        } => {
            let indexed_children: Vec<(usize, SplitNode)> = children
                .iter()
                .enumerate()
                .filter_map(|(index, child)| {
                    runtime_split_node(child, windows).map(|child| (index, child))
                })
                .collect();
            match indexed_children.len() {
                0 => None,
                1 => indexed_children.into_iter().next().map(|(_, child)| child),
                _ => {
                    let restored_weights = weights
                        .as_ref()
                        .filter(|weights| weights.len() == children.len())
                        .map(|weights| {
                            indexed_children
                                .iter()
                                .map(|(index, _)| weights[*index])
                                .collect()
                        })
                        .unwrap_or_else(|| vec![1.0; indexed_children.len()]);
                    Some(SplitNode::Split {
                        orientation: *orientation,
                        children: indexed_children
                            .into_iter()
                            .map(|(_, child)| child)
                            .collect(),
                        weights: restored_weights,
                    })
                }
            }
        }
    }
}

pub(crate) fn split_restack_order(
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

pub(crate) fn split_tree_keys(node: &SplitNode) -> HashSet<WindowKey> {
    let mut keys = HashSet::new();
    collect_split_tree_keys(node, &mut keys);
    keys
}

pub(crate) fn split_forest_keys(roots: &[SplitNode]) -> HashSet<WindowKey> {
    let mut keys = HashSet::new();
    for root in roots {
        collect_split_tree_keys(root, &mut keys);
    }
    keys
}

fn split_tree_contains_key(node: &SplitNode, key: &WindowKey) -> bool {
    match node {
        SplitNode::Leaf(leaf_key) => leaf_key == key,
        SplitNode::Split { children, .. } => children
            .iter()
            .any(|child| split_tree_contains_key(child, key)),
    }
}

pub(crate) fn split_root_containing<'a>(
    roots: &'a [SplitNode],
    key: &WindowKey,
) -> Option<&'a SplitNode> {
    roots.iter().find(|root| split_tree_contains_key(root, key))
}

pub(crate) fn split_tree_leaf_keys(node: &SplitNode) -> Vec<WindowKey> {
    let mut keys = Vec::new();
    collect_split_tree_leaf_keys(node, &mut keys);
    keys
}

fn valid_weights(children: &[SplitNode], weights: &[f64]) -> Vec<f64> {
    let mut valid: Vec<f64> = (0..children.len())
        .map(|index| {
            weights
                .get(index)
                .copied()
                .filter(|weight| weight.is_finite() && *weight > 0.0)
                .unwrap_or(1.0)
        })
        .collect();
    let total: f64 = valid.iter().sum();
    if total <= 0.0 {
        valid.fill(1.0);
    }
    valid
}

fn split_child_frames(node: &SplitNode, frame: Frame) -> Vec<Frame> {
    let SplitNode::Split {
        orientation,
        children,
        weights,
    } = node
    else {
        return Vec::new();
    };
    if children.is_empty() {
        return Vec::new();
    }

    let weights = valid_weights(children, weights);
    let total: f64 = weights.iter().sum();
    let axis_start = match orientation {
        SplitOrientation::Vertical => frame.x,
        SplitOrientation::Horizontal => frame.y,
    };
    let axis_size = match orientation {
        SplitOrientation::Vertical => frame.width,
        SplitOrientation::Horizontal => frame.height,
    };
    let axis_end = axis_start + axis_size;
    let mut cumulative_weight = 0.0;
    let mut child_start = axis_start;

    children
        .iter()
        .enumerate()
        .map(|(index, _)| {
            cumulative_weight += weights[index];
            let child_end = if index + 1 == children.len() {
                axis_end
            } else {
                (axis_start + axis_size * cumulative_weight / total).round()
            };
            let child_size = (child_end - child_start).max(0.0);
            let child_frame = match orientation {
                SplitOrientation::Vertical => Frame {
                    x: child_start,
                    y: frame.y,
                    width: child_size,
                    height: frame.height,
                },
                SplitOrientation::Horizontal => Frame {
                    x: frame.x,
                    y: child_start,
                    width: frame.width,
                    height: child_size,
                },
            };
            child_start = child_end;
            child_frame
        })
        .collect()
}

fn collect_tab_fractions(node: &SplitNode, parent_fraction: f64, out: &mut Vec<f64>) {
    match node {
        SplitNode::Leaf(_) => out.push(parent_fraction),
        SplitNode::Split {
            orientation,
            children,
            weights,
        } => {
            let weights = valid_weights(children, weights);
            let total: f64 = weights.iter().sum();
            let leaf_counts: Vec<usize> = children
                .iter()
                .map(|child| split_tree_leaf_keys(child).len())
                .collect();
            let total_leaves = leaf_counts.iter().sum::<usize>().max(1) as f64;
            for (index, child) in children.iter().enumerate() {
                let fraction = match orientation {
                    SplitOrientation::Vertical => weights[index] / total,
                    SplitOrientation::Horizontal => leaf_counts[index] as f64 / total_leaves,
                };
                collect_tab_fractions(child, parent_fraction * fraction, out);
            }
        }
    }
}

pub(crate) fn split_tree_leaf_fractions(node: &SplitNode) -> Vec<f64> {
    let mut fractions = Vec::new();
    collect_tab_fractions(node, 1.0, &mut fractions);
    fractions
}

fn focus_sequence_for_group_keys(
    group: &[usize],
    window_keys: &[WindowKey],
    roots: &[SplitNode],
) -> Vec<usize> {
    let split_keys = split_forest_keys(roots);
    let mut sequence = Vec::new();

    for &index in group {
        let key = &window_keys[index];
        if !split_keys.contains(key) {
            sequence.push(index);
            continue;
        }

        let Some(root) = split_root_containing(roots, key) else {
            continue;
        };
        if first_split_leaf(root) != Some(key) {
            continue;
        }
        for leaf_key in split_tree_leaf_keys(root) {
            if let Some(leaf_index) = window_keys.iter().position(|key| *key == leaf_key) {
                sequence.push(leaf_index);
            }
        }
    }

    sequence
}

pub(crate) fn focus_sequence_for_group(
    group: &[usize],
    windows: &[ManagedWindow],
    roots: &[SplitNode],
) -> Vec<usize> {
    let window_keys: Vec<WindowKey> = windows.iter().map(ManagedWindow::key).collect();
    focus_sequence_for_group_keys(group, &window_keys, roots)
}

fn base_sequence_for_group_keys(
    group: &[usize],
    window_keys: &[WindowKey],
    roots: &[SplitNode],
) -> Vec<usize> {
    let split_keys = split_forest_keys(roots);

    group
        .iter()
        .copied()
        .filter(|&index| {
            let key = &window_keys[index];
            if !split_keys.contains(key) {
                return true;
            }

            split_root_containing(roots, key).and_then(first_split_leaf) == Some(key)
        })
        .collect()
}

pub(crate) fn base_sequence_for_group(
    group: &[usize],
    windows: &[ManagedWindow],
    roots: &[SplitNode],
) -> Vec<usize> {
    let window_keys: Vec<WindowKey> = windows.iter().map(ManagedWindow::key).collect();
    base_sequence_for_group_keys(group, &window_keys, roots)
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
            weights,
        } => {
            let mut indexed_children: Vec<(usize, SplitNode)> = children
                .into_iter()
                .enumerate()
                .filter_map(|(i, child)| prune_split_tree(child, valid_keys).map(|c| (i, c)))
                .collect();
            match indexed_children.len() {
                0 => None,
                1 => Some(indexed_children.remove(0).1),
                _ => {
                    let new_weights: Vec<f64> = indexed_children
                        .iter()
                        .map(|&(i, _)| weights.get(i).copied().unwrap_or(1.0))
                        .collect();
                    let sum: f64 = new_weights.iter().sum();
                    let normalized: Vec<f64> = new_weights.iter().map(|w| w / sum).collect();
                    Some(SplitNode::Split {
                        orientation,
                        children: indexed_children.into_iter().map(|(_, c)| c).collect(),
                        weights: normalized,
                    })
                }
            }
        }
    }
}

pub(crate) fn insert_split_into_forest(
    roots: &mut Vec<SplitNode>,
    anchor: WindowKey,
    focused: WindowKey,
    orientation: SplitOrientation,
) {
    let anchor_root = roots
        .iter()
        .position(|root| split_tree_keys(root).contains(&anchor));
    let focused_root = roots
        .iter()
        .position(|root| split_tree_keys(root).contains(&focused));

    match (anchor_root, focused_root) {
        (None, None) => roots.push(insert_split_delta(None, anchor, focused, orientation)),
        (Some(root_index), None) | (None, Some(root_index)) => {
            let root = roots.remove(root_index);
            roots.insert(
                root_index,
                insert_split_delta(Some(root), anchor, focused, orientation),
            );
        }
        (Some(anchor_index), Some(focused_index)) if anchor_index == focused_index => {
            let root = roots.remove(anchor_index);
            roots.insert(
                anchor_index,
                insert_split_delta(Some(root), anchor, focused, orientation),
            );
        }
        (Some(anchor_index), Some(focused_index)) => {
            let (higher, lower) = if anchor_index > focused_index {
                (anchor_index, focused_index)
            } else {
                (focused_index, anchor_index)
            };
            let higher_root = roots.remove(higher);
            let lower_root = roots.remove(lower);
            let (anchor_root, focused_root) = if anchor_index == higher {
                (higher_root, lower_root)
            } else {
                (lower_root, higher_root)
            };
            roots.insert(
                lower,
                insert_split_relative(anchor_root, &anchor, focused_root, orientation),
            );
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
            weights: vec![1.0, 1.0],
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
        weights: vec![1.0, 1.0],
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
            weights,
        } => {
            let mut remaining = Vec::with_capacity(children.len());
            let mut remaining_weights = Vec::with_capacity(children.len());
            let mut extracted = None;
            for (i, child) in children.into_iter().enumerate() {
                if extracted.is_none() && split_tree_keys(&child).contains(focused) {
                    let (child_remaining, child_extracted) =
                        extract_movable_subtree(child, focused, anchor);
                    if let Some(child) = child_remaining {
                        remaining.push(child);
                        remaining_weights.push(weights[i]);
                    }
                    extracted = child_extracted;
                } else {
                    remaining.push(child);
                    remaining_weights.push(weights[i]);
                }
            }

            let remaining = match remaining.len() {
                0 => None,
                1 => remaining.into_iter().next(),
                _ => {
                    let sum: f64 = remaining_weights.iter().sum();
                    let normalized: Vec<f64> = remaining_weights.iter().map(|w| w / sum).collect();
                    Some(SplitNode::Split {
                        orientation,
                        children: remaining,
                        weights: normalized,
                    })
                }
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
            weights,
        } => {
            for child in &mut children {
                if split_tree_keys(child).contains(anchor) {
                    let replacement =
                        insert_split_relative(child.clone(), anchor, inserted, orientation);
                    *child = replacement;
                    return SplitNode::Split {
                        orientation: existing_orientation,
                        children,
                        weights,
                    };
                }
            }
            SplitNode::Split {
                orientation: existing_orientation,
                children,
                weights,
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
        SplitNode::Split { children, .. } => {
            for (child, child_frame) in children.iter().zip(split_child_frames(node, frame)) {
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SplitDivider {
    pub(crate) node_path: Vec<usize>,
    pub(crate) divider_index: usize,
}

fn point_in_frame(cursor: (f64, f64), frame: Frame, threshold: f64) -> bool {
    cursor.0 >= frame.x - threshold
        && cursor.0 <= frame.x + frame.width + threshold
        && cursor.1 >= frame.y - threshold
        && cursor.1 <= frame.y + frame.height + threshold
}

fn find_split_divider(
    node: &SplitNode,
    frame: Frame,
    cursor: (f64, f64),
    threshold: f64,
    path: &mut Vec<usize>,
    best: &mut Option<(f64, usize, SplitDivider)>,
) {
    let SplitNode::Split {
        orientation,
        children,
        ..
    } = node
    else {
        return;
    };
    if children.len() < 2 || !point_in_frame(cursor, frame, threshold) {
        return;
    }

    let child_frames = split_child_frames(node, frame);
    for (index, child_frame) in child_frames.iter().enumerate().take(children.len() - 1) {
        let divider_position = match orientation {
            SplitOrientation::Vertical => child_frame.x + child_frame.width,
            SplitOrientation::Horizontal => child_frame.y + child_frame.height,
        };
        let cursor_position = match orientation {
            SplitOrientation::Vertical => cursor.0,
            SplitOrientation::Horizontal => cursor.1,
        };
        let distance = (divider_position - cursor_position).abs();
        if distance <= threshold {
            let depth = path.len();
            let should_replace = best.as_ref().is_none_or(|(best_distance, best_depth, _)| {
                distance < *best_distance || (distance == *best_distance && depth > *best_depth)
            });
            if should_replace {
                *best = Some((
                    distance,
                    depth,
                    SplitDivider {
                        node_path: path.clone(),
                        divider_index: index,
                    },
                ));
            }
        }
    }

    for (index, (child, child_frame)) in children.iter().zip(child_frames).enumerate() {
        path.push(index);
        find_split_divider(child, child_frame, cursor, threshold, path, best);
        path.pop();
    }
}

pub(crate) fn split_divider_at_cursor(
    node: &SplitNode,
    cursor: (f64, f64),
    split_frame: Frame,
    threshold: f64,
) -> Option<SplitDivider> {
    let mut best = None;
    find_split_divider(
        node,
        split_frame,
        cursor,
        threshold,
        &mut Vec::new(),
        &mut best,
    );
    best.map(|(_, _, divider)| divider)
}

pub(crate) fn split_divider_opposite_keys(
    node: &SplitNode,
    divider: &SplitDivider,
    dragged_key: &WindowKey,
) -> Option<Vec<WindowKey>> {
    let mut split = node;
    for &child_index in &divider.node_path {
        let SplitNode::Split { children, .. } = split else {
            return None;
        };
        split = children.get(child_index)?;
    }

    let SplitNode::Split { children, .. } = split else {
        return None;
    };
    let leading = children.get(divider.divider_index)?;
    let trailing = children.get(divider.divider_index + 1)?;
    if split_tree_keys(leading).contains(dragged_key) {
        Some(split_tree_leaf_keys(trailing))
    } else if split_tree_keys(trailing).contains(dragged_key) {
        Some(split_tree_leaf_keys(leading))
    } else {
        None
    }
}

fn observed_split_axis_size(
    node: &SplitNode,
    axis: SplitOrientation,
    frames: &[(WindowKey, Frame)],
) -> Option<f64> {
    match node {
        SplitNode::Leaf(key) => frames
            .iter()
            .find(|(frame_key, _)| frame_key == key)
            .map(|(_, frame)| match axis {
                SplitOrientation::Vertical => frame.width,
                SplitOrientation::Horizontal => frame.height,
            })
            .filter(|size| size.is_finite() && *size > 0.0),
        SplitNode::Split {
            orientation,
            children,
            ..
        } => {
            let sizes: Vec<f64> = children
                .iter()
                .map(|child| observed_split_axis_size(child, axis, frames))
                .collect::<Option<_>>()?;
            if *orientation == axis {
                Some(sizes.into_iter().sum())
            } else {
                sizes.into_iter().reduce(f64::max)
            }
        }
    }
}

pub(crate) fn split_divider_cursor_from_opposite_frames(
    node: &SplitNode,
    divider: &SplitDivider,
    dragged_key: &WindowKey,
    opposite_frames: &[(WindowKey, Frame)],
    split_frame: Frame,
    cursor: (f64, f64),
) -> Option<(f64, f64)> {
    let mut split = node;
    let mut local_frame = split_frame;
    for &child_index in &divider.node_path {
        let child_frames = split_child_frames(split, local_frame);
        let SplitNode::Split { children, .. } = split else {
            return None;
        };
        split = children.get(child_index)?;
        local_frame = *child_frames.get(child_index)?;
    }

    let SplitNode::Split {
        orientation,
        children,
        ..
    } = split
    else {
        return None;
    };
    let child_frames = split_child_frames(split, local_frame);
    let leading = children.get(divider.divider_index)?;
    let trailing = children.get(divider.divider_index + 1)?;
    let leading_frame = child_frames.get(divider.divider_index)?;
    let trailing_frame = child_frames.get(divider.divider_index + 1)?;
    let dragged_is_leading = split_tree_keys(leading).contains(dragged_key);
    let dragged_is_trailing = split_tree_keys(trailing).contains(dragged_key);
    if !dragged_is_leading && !dragged_is_trailing {
        return None;
    }

    let opposite = if dragged_is_leading {
        trailing
    } else {
        leading
    };
    let opposite_size = observed_split_axis_size(opposite, *orientation, opposite_frames)?;
    if !opposite_size.is_finite() || opposite_size <= 0.0 {
        return None;
    }

    let divider_position = match (orientation, dragged_is_leading) {
        (SplitOrientation::Vertical, true) => {
            trailing_frame.x + trailing_frame.width - opposite_size
        }
        (SplitOrientation::Vertical, false) => leading_frame.x + opposite_size,
        (SplitOrientation::Horizontal, true) => {
            trailing_frame.y + trailing_frame.height - opposite_size
        }
        (SplitOrientation::Horizontal, false) => leading_frame.y + opposite_size,
    };

    Some(match orientation {
        SplitOrientation::Vertical => (divider_position, cursor.1),
        SplitOrientation::Horizontal => (cursor.0, divider_position),
    })
}

fn update_split_divider_at_path(
    node: &mut SplitNode,
    frame: Frame,
    path: &[usize],
    divider_index: usize,
    cursor: (f64, f64),
) -> bool {
    if let Some((&child_index, remaining_path)) = path.split_first() {
        let child_frames = split_child_frames(node, frame);
        let SplitNode::Split { children, .. } = node else {
            return false;
        };
        let (Some(child), Some(child_frame)) = (
            children.get_mut(child_index),
            child_frames.get(child_index).copied(),
        ) else {
            return false;
        };
        return update_split_divider_at_path(
            child,
            child_frame,
            remaining_path,
            divider_index,
            cursor,
        );
    }

    let SplitNode::Split {
        orientation,
        children,
        weights,
    } = node
    else {
        return false;
    };
    if divider_index + 1 >= children.len() {
        return false;
    }

    let valid = valid_weights(children, weights);
    let total_weight: f64 = valid.iter().sum();
    let axis_size = match orientation {
        SplitOrientation::Vertical => frame.width,
        SplitOrientation::Horizontal => frame.height,
    };
    if axis_size <= 0.0 {
        return false;
    }
    let cursor_position = match orientation {
        SplitOrientation::Vertical => cursor.0 - frame.x,
        SplitOrientation::Horizontal => cursor.1 - frame.y,
    };
    let leading_weight: f64 = valid[..divider_index].iter().sum();
    let adjacent_weight = valid[divider_index] + valid[divider_index + 1];
    let leading_size = leading_weight / total_weight * axis_size;
    let adjacent_size = adjacent_weight / total_weight * axis_size;
    if adjacent_size <= 0.0 {
        return false;
    }

    let fraction =
        ((cursor_position - leading_size) / adjacent_size).clamp(f64::EPSILON, 1.0 - f64::EPSILON);
    let left = fraction * adjacent_weight;
    let right = adjacent_weight - left;
    let changed = (valid[divider_index] - left).abs() > f64::EPSILON
        || (valid[divider_index + 1] - right).abs() > f64::EPSILON;
    *weights = valid;
    weights[divider_index] = left;
    weights[divider_index + 1] = right;
    changed
}

pub(crate) fn update_split_divider_from_cursor(
    node: &mut SplitNode,
    divider: &SplitDivider,
    cursor: (f64, f64),
    split_frame: Frame,
) -> bool {
    update_split_divider_at_path(
        node,
        split_frame,
        &divider.node_path,
        divider.divider_index,
        cursor,
    )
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

pub(crate) fn active_split_tab_rows(root: &SplitNode, active: bool) -> u8 {
    if active && split_tree_leaf_keys(root).len() > 1 {
        2
    } else {
        1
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
        let count = children.len();
        SplitNode::Split {
            orientation,
            children,
            weights: vec![1.0; count],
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
    fn forest_helpers_combine_keys_and_find_each_independent_tree() {
        let roots = vec![
            split(
                SplitOrientation::Vertical,
                vec![SplitNode::Leaf(key(1)), SplitNode::Leaf(key(2))],
            ),
            split(
                SplitOrientation::Horizontal,
                vec![SplitNode::Leaf(key(4)), SplitNode::Leaf(key(5))],
            ),
        ];

        assert_eq!(
            split_forest_keys(&roots),
            HashSet::from([key(1), key(2), key(4), key(5)])
        );
        assert_eq!(
            split_root_containing(&roots, &key(2)).map(split_tree_leaf_keys),
            Some(vec![key(1), key(2)])
        );
        assert_eq!(
            split_root_containing(&roots, &key(5)).map(split_tree_leaf_keys),
            Some(vec![key(4), key(5)])
        );
        assert!(split_root_containing(&roots, &key(3)).is_none());
    }

    #[test]
    fn unrelated_new_split_is_appended_as_an_independent_tree() {
        let existing = split(
            SplitOrientation::Vertical,
            vec![SplitNode::Leaf(key(1)), SplitNode::Leaf(key(2))],
        );
        let mut roots = vec![existing.clone()];

        insert_split_into_forest(&mut roots, key(3), key(4), SplitOrientation::Horizontal);

        assert_eq!(roots.len(), 2);
        assert_eq!(split_tree_leaf_keys(&roots[0]), vec![key(1), key(2)]);
        assert_eq!(split_tree_leaf_keys(&roots[1]), vec![key(3), key(4)]);
    }

    #[test]
    fn focus_sequence_expands_each_independent_tree_at_its_master() {
        let window_keys: Vec<WindowKey> = (1..=6).map(key).collect();
        let roots = vec![
            split(
                SplitOrientation::Vertical,
                vec![SplitNode::Leaf(key(2)), SplitNode::Leaf(key(4))],
            ),
            split(
                SplitOrientation::Horizontal,
                vec![SplitNode::Leaf(key(5)), SplitNode::Leaf(key(1))],
            ),
        ];

        assert_eq!(
            focus_sequence_for_group_keys(&[0, 1, 2, 3, 4, 5], &window_keys, &roots),
            vec![1, 3, 2, 4, 0, 5]
        );
    }

    #[test]
    fn base_sequence_keeps_one_master_per_independent_tree() {
        let window_keys: Vec<WindowKey> = (1..=6).map(key).collect();
        let roots = vec![
            split(
                SplitOrientation::Vertical,
                vec![SplitNode::Leaf(key(2)), SplitNode::Leaf(key(4))],
            ),
            split(
                SplitOrientation::Horizontal,
                vec![SplitNode::Leaf(key(5)), SplitNode::Leaf(key(1))],
            ),
        ];

        assert_eq!(
            base_sequence_for_group_keys(&[0, 1, 2, 3, 4, 5], &window_keys, &roots),
            vec![1, 2, 4, 5]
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
    fn splitting_a_weighted_pane_preserves_its_parent_width() {
        let root = SplitNode::Split {
            orientation: SplitOrientation::Vertical,
            children: vec![SplitNode::Leaf(key(1)), SplitNode::Leaf(key(2))],
            weights: vec![1.0, 3.0],
        };
        let result = insert_split_delta(Some(root), key(2), key(3), SplitOrientation::Horizontal);
        let SplitNode::Split { weights, .. } = result else {
            panic!("expected existing split root");
        };

        assert_eq!(weights, vec![1.0, 3.0]);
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
            ..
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
            ..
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
            ..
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
    fn weighted_vertical_layout_and_slave_tabs_share_the_same_boundaries() {
        let root = SplitNode::Split {
            orientation: SplitOrientation::Vertical,
            children: vec![SplitNode::Leaf(key(1)), SplitNode::Leaf(key(2))],
            weights: vec![1.0, 3.0],
        };
        let frame = Frame {
            x: 0.0,
            y: 44.0,
            width: 1001.0,
            height: 700.0,
        };
        let placements = active_split_placements(&root, frame, true);
        let fractions = split_tree_leaf_fractions(&root);

        assert_eq!(placements[0].1.width, 250.0);
        assert_eq!(placements[1].1.x, 250.0);
        assert_eq!(placements[1].1.width, 751.0);
        assert_eq!(fractions, vec![0.25, 0.75]);
    }

    #[test]
    fn divider_drag_updates_only_the_captured_adjacent_weights() {
        let mut root = SplitNode::Split {
            orientation: SplitOrientation::Vertical,
            children: vec![
                SplitNode::Leaf(key(1)),
                SplitNode::Leaf(key(2)),
                SplitNode::Leaf(key(3)),
            ],
            weights: vec![1.0, 1.0, 1.0],
        };
        let frame = Frame {
            x: 0.0,
            y: 44.0,
            width: 900.0,
            height: 700.0,
        };
        let divider = split_divider_at_cursor(&root, (600.0, 300.0), frame, 6.0).unwrap();

        assert_eq!(divider.divider_index, 1);
        assert!(update_split_divider_from_cursor(
            &mut root,
            &divider,
            (750.0, 300.0),
            frame,
        ));
        let SplitNode::Split { weights, .. } = root else {
            panic!("expected split");
        };
        assert_eq!(weights[0], 1.0);
        assert!((weights[1] - 1.5).abs() < 0.000_001);
        assert!((weights[2] - 0.5).abs() < 0.000_001);
    }

    #[test]
    fn nested_divider_capture_respects_its_local_segment() {
        let nested = split(
            SplitOrientation::Horizontal,
            vec![SplitNode::Leaf(key(2)), SplitNode::Leaf(key(3))],
        );
        let mut root = split(
            SplitOrientation::Vertical,
            vec![SplitNode::Leaf(key(1)), nested],
        );
        let frame = Frame {
            x: 0.0,
            y: 0.0,
            width: 1000.0,
            height: 800.0,
        };

        let divider = split_divider_at_cursor(&root, (750.0, 400.0), frame, 6.0).unwrap();
        assert_eq!(divider.node_path, vec![1]);
        assert_eq!(divider.divider_index, 0);
        assert!(split_divider_at_cursor(&root, (250.0, 400.0), frame, 6.0).is_none());
        assert!(update_split_divider_from_cursor(
            &mut root,
            &divider,
            (750.0, 600.0),
            frame,
        ));
        let SplitNode::Split { children, .. } = root else {
            panic!("expected root split");
        };
        let SplitNode::Split { weights, .. } = &children[1] else {
            panic!("expected nested split");
        };
        assert!((weights[0] - 1.5).abs() < 0.000_001);
        assert!((weights[1] - 0.5).abs() < 0.000_001);
    }

    #[test]
    fn every_active_split_reserves_the_slave_tab_row() {
        let vertical = split(
            SplitOrientation::Vertical,
            vec![SplitNode::Leaf(key(1)), SplitNode::Leaf(key(2))],
        );
        let horizontal = split(
            SplitOrientation::Horizontal,
            vec![SplitNode::Leaf(key(1)), SplitNode::Leaf(key(2))],
        );

        assert_eq!(active_split_tab_rows(&vertical, true), 2);
        assert_eq!(active_split_tab_rows(&vertical, false), 1);
        assert_eq!(active_split_tab_rows(&horizontal, true), 2);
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
