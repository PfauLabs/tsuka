//! Directed graphs: each node with the nodes its edges lead to. A node without edges of its own needs no entry.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::iter;

pub(crate) type Graph<N> = BTreeMap<N, BTreeSet<N>>;

pub(crate) fn from_edges<N: Ord>(edges: impl IntoIterator<Item = (N, N)>) -> Graph<N> {
    let mut graph = Graph::new();
    for (from, to) in edges {
        graph.entry(from).or_default().insert(to);
    }
    graph
}

pub(crate) fn targets<N: Ord + Copy>(graph: &Graph<N>, node: N) -> impl Iterator<Item = N> {
    graph.get(&node).into_iter().flatten().copied()
}

/// Strongly connected components with more than one node, each sorted, in order of their smallest node.
pub(crate) fn cycles<N: Ord + Copy>(graph: &Graph<N>) -> Vec<Vec<N>> {
    // The nodes visited so far: where each is in `stack`, or `None` once its component is complete.
    let mut visited = BTreeMap::new();
    let mut stack = Vec::new();
    let mut components = Vec::new();
    let enter = |node, visited: &mut BTreeMap<N, Option<usize>>, stack: &mut Vec<N>| {
        let position = stack.len();
        visited.insert(node, Some(position));
        stack.push(node);
        Call { position, low: position, targets: targets(graph, node) }
    };

    for &start in graph.keys() {
        if visited.contains_key(&start) {
            continue;
        }
        // Tarjan's algorithm with an explicit call stack.
        let mut calls = vec![enter(start, &mut visited, &mut stack)];
        while let Some(call) = calls.last_mut() {
            if let Some(target) = call.targets.next() {
                match visited.get(&target) {
                    Some(&Some(position)) => call.low = call.low.min(position),
                    Some(None) => {}
                    None => calls.push(enter(target, &mut visited, &mut stack)),
                }
                continue;
            }
            let (position, low) = (call.position, call.low);
            calls.pop();
            if let Some(parent) = calls.last_mut() {
                parent.low = parent.low.min(low);
            }
            if low == position {
                let mut component = Vec::new();
                while stack.len() > position
                    && let Some(member) = stack.pop()
                {
                    visited.insert(member, None);
                    component.push(member);
                }
                if component.len() > 1 {
                    component.sort_unstable();
                    components.push(component);
                }
            }
        }
    }
    components.sort_unstable();
    components
}

/// A node on the call stack of `cycles`.
struct Call<T> {
    position: usize,
    /// The lowest position in the stack that the node is known to reach.
    low: usize,
    targets: T,
}

/// All nodes reachable from `start` via edges permitted by `allow_edge`, `start` included.
pub(crate) fn reachable_from<N: Ord + Copy>(
    graph: &Graph<N>,
    start: N,
    allow_edge: impl Fn(N, N) -> bool,
) -> BTreeSet<N> {
    let mut seen = BTreeSet::from([start]);
    let mut queue = VecDeque::from([start]);
    while let Some(node) = queue.pop_front() {
        for target in targets(graph, node) {
            if allow_edge(node, target) && seen.insert(target) {
                queue.push_back(target);
            }
        }
    }
    seen
}

/// The shortest path from `from` to `to` through nodes allowed by `inside`, both ends included.
pub(crate) fn shortest_path<N: Ord + Copy>(
    graph: &Graph<N>,
    from: N,
    to: N,
    inside: impl Fn(N) -> bool,
) -> Option<Vec<N>> {
    let mut previous = BTreeMap::from([(from, None)]);
    let mut queue = VecDeque::from([from]);
    while let Some(node) = queue.pop_front() {
        if node == to {
            let mut path: Vec<N> = iter::successors(Some(to), |node| previous.get(node).copied().flatten()).collect();
            path.reverse();
            return Some(path);
        }
        for target in targets(graph, node) {
            if inside(target)
                && let Entry::Vacant(slot) = previous.entry(target)
            {
                slot.insert(Some(node));
                queue.push_back(target);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_graphs_and_nodes_without_an_entry() {
        let empty = Graph::<usize>::new();
        assert!(cycles(&empty).is_empty());
        assert_eq!(shortest_path(&empty, 0, 1, |_| true), None);

        let small = from_edges([(0, 99)]);
        assert!(cycles(&small).is_empty());
        assert_eq!(shortest_path(&small, 0, 99, |_| true), Some(vec![0, 99]));
        assert_eq!(shortest_path(&small, 99, 0, |_| true), None);
    }

    #[test]
    fn singletons_self_loops_and_diamond_dag_have_no_multi_node_cycles() {
        let self_loop = from_edges([(0, 0)]);
        assert!(cycles(&self_loop).is_empty());
        assert_eq!(shortest_path(&self_loop, 0, 0, |_| true), Some(vec![0]));

        let diamond = from_edges([(0, 1), (0, 2), (1, 3), (2, 3)]);
        assert!(cycles(&diamond).is_empty());
        assert_eq!(shortest_path(&diamond, 0, 3, |_| true), Some(vec![0, 1, 3]));
        assert_eq!(shortest_path(&diamond, 0, 3, |n| n != 1), Some(vec![0, 2, 3]));
        assert_eq!(shortest_path(&diamond, 0, 3, |n| n != 1 && n != 2), None);
        assert_eq!(shortest_path(&diamond, 3, 0, |_| true), None);
        assert_eq!(shortest_path(&diamond, 1, 2, |_| true), None);
        assert_eq!(reachable_from(&diamond, 0, |_, _| true), BTreeSet::from([0, 1, 2, 3]));
        assert_eq!(reachable_from(&diamond, 0, |from, _| from != 1), BTreeSet::from([0, 1, 2, 3]));
        assert_eq!(reachable_from(&diamond, 0, |_, to| to != 3), BTreeSet::from([0, 1, 2]));
    }

    #[test]
    fn finds_multiple_sccs_and_disconnected_components() {
        // Component A: 0 <-> 1, bridge 1 -> 2, Component B: 2 -> 3 -> 4 -> 2
        let graph = from_edges([(0, 1), (1, 0), (1, 2), (2, 3), (3, 4), (4, 2)]);
        assert_eq!(cycles(&graph), vec![vec![0, 1], vec![2, 3, 4]]);
        assert_eq!(shortest_path(&graph, 2, 0, |_| true), None);
        assert_eq!(shortest_path(&graph, 0, 5, |_| true), None);
        assert_eq!(shortest_path(&graph, 0, 4, |_| true), Some(vec![0, 1, 2, 3, 4]));
        assert_eq!(shortest_path(&graph, 0, 4, |n| n != 2), None);
    }

    #[test]
    fn long_chains_do_not_overflow_the_stack() {
        let count = 200_000;
        let ring = from_edges((0..count).map(|node| (node, (node + 1) % count)));
        assert_eq!(cycles(&ring), vec![(0..count).collect::<Vec<_>>()]);
        assert_eq!(shortest_path(&ring, 0, count - 1, |_| true).map(|path| path.len()), Some(count));
    }
}
