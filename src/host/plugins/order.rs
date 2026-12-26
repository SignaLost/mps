//! The order plugins load in, from their dependencies; circles are refused.

use crate::host::plugins::version::{Range, Version};
use std::path::PathBuf;

/// when a plugin loads relative to one it depends on
#[derive(Clone, Copy, PartialEq, Debug)]
pub(in crate::host) enum Order {
    /// the dependency first, unless a strict rule needs otherwise
    Auto,
    /// strictly after the dependency (to use what it provides)
    After,
    /// strictly before it (to shadow or prepare for it)
    Before,
}

/// a plugin found on disk, checked and ready to load
pub(in crate::host) struct Found {
    pub(in crate::host) name: String,
    pub(in crate::host) dir: PathBuf,
    pub(in crate::host) version: Version,
    pub(in crate::host) deps: Vec<Dep>,
    pub(in crate::host) exports: crate::host::plugins::manifest::Exports,
    pub(in crate::host) declared: crate::host::plugins::manifest::Declared,
}

pub(in crate::host) struct Dep {
    pub(in crate::host) name: String,
    pub(in crate::host) range: Range,
    pub(in crate::host) required: bool,
    pub(in crate::host) order: Order,
}

/// the order to load plugins in (indexes into `found`, which is sorted by name), and why the
/// others can't load: a missing or wrong-version dependency, a required one
/// that fails, or strict order rules that contradict each other. "after" and "before"
/// are kept strictly; "auto" puts the dependency first where that breaks no strict rule.
/// Otherwise plugins load by name.
pub(in crate::host) fn load_order(found: &[Found], off: &std::collections::HashSet<String>) -> (Vec<usize>, Vec<(usize, String)>) {
    let n = found.len();
    let idx = |name: &str| found.iter().position(|f| f.name == name);
    let mut failed: Vec<Option<String>> = vec![None; n];
    for (i, f) in found.iter().enumerate() {
        for d in &f.deps {
            match idx(&d.name) {
                None if !d.required => {}
                None if off.contains(&d.name) => failed[i] = Some(format!("it needs the plugin \"{}\" {}, which is turned off", d.name, d.range)),
                None => failed[i] = Some(format!("it needs the plugin \"{}\" {}, which is not installed", d.name, d.range)),
                Some(j) if !d.range.contains(&found[j].version) => {
                    failed[i] = Some(format!("it needs \"{}\" {}, and version {} is installed", d.name, d.range, found[j].version))
                }
                Some(_) => {}
            }
            if failed[i].is_some() {
                break;
            }
        }
    }
    // dependencies that go round in a circle (a needs b, b needs a, directly or through
    // others, ones that aren't required included) are refused: every plugin in the circle stays out
    let mut needs: Vec<Vec<usize>> = vec![vec![]; n];
    for (i, f) in found.iter().enumerate() {
        needs[i] = f.deps.iter().filter_map(|d| idx(&d.name)).collect();
    }
    for i in 0..n {
        if failed[i].is_some() {
            continue;
        }
        if needs[i].iter().any(|&j| reaches(&needs, j, i)) {
            let mut circle: Vec<&str> = (0..n).filter(|&k| reaches(&needs, i, k) && reaches(&needs, k, i)).map(|k| found[k].name.as_str()).collect();
            circle.sort();
            failed[i] = Some(format!("its dependencies go round in a circle ({}); a plugin can't need one that needs it", circle.join(" ⟷ ")));
        }
    }
    loop {
        // a required dependency that can't load takes its dependents with it
        loop {
            let mut changed = false;
            for i in 0..n {
                if failed[i].is_some() {
                    continue;
                }
                if let Some(d) = found[i].deps.iter().find(|d| d.required && idx(&d.name).is_some_and(|j| failed[j].is_some())) {
                    failed[i] = Some(format!("it needs \"{}\", which can't load", d.name));
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        // strict rules: edges a -> b (a loads first)
        let mut edges: Vec<Vec<usize>> = vec![vec![]; n];
        for (i, f) in found.iter().enumerate() {
            if failed[i].is_some() {
                continue;
            }
            for d in &f.deps {
                let Some(j) = idx(&d.name).filter(|j| failed[*j].is_none()) else { continue };
                match d.order {
                    Order::After => edges[j].push(i),
                    Order::Before => edges[i].push(j),
                    Order::Auto => {}
                }
            }
        }
        // plugins caught in a circle of strict rules can't load
        let (_, left) = topo(&edges, &failed, found);
        if left.is_empty() {
            // "auto" rules, where they don't close a circle
            for (i, f) in found.iter().enumerate() {
                if failed[i].is_some() {
                    continue;
                }
                for d in &f.deps {
                    let Some(j) = idx(&d.name).filter(|j| failed[*j].is_none()) else { continue };
                    if d.order == Order::Auto && !reaches(&edges, i, j) {
                        edges[j].push(i);
                    }
                }
            }
            let (order, _) = topo(&edges, &failed, found);
            return (order, failed.into_iter().enumerate().filter_map(|(i, f)| f.map(|why| (i, why))).collect());
        }
        // (the ones whose own rules make the circle; a plugin that is only ordered against stays in)
        let in_left = |name: &str| idx(name).is_some_and(|j| left.contains(&j));
        let mut blame: Vec<usize> = left.iter().copied().filter(|&i| found[i].deps.iter().any(|d| d.order != Order::Auto && in_left(&d.name))).collect();
        if blame.is_empty() {
            blame = left.clone();
        }
        let names: Vec<&str> = blame.iter().map(|i| found[*i].name.as_str()).collect();
        for &i in &blame {
            failed[i] = Some(format!("the load order rules of {} contradict each other (\"before\" and \"after\" go round in a circle)", names.join(", ")));
        }
    }
}

/// Kahn's algorithm, picking the first name among plugins that are ready; returns the
/// order and the plugins it couldn't place (in a circle)
pub(in crate::host) fn topo(edges: &[Vec<usize>], failed: &[Option<String>], found: &[Found]) -> (Vec<usize>, Vec<usize>) {
    let n = edges.len();
    let mut indeg = vec![0usize; n];
    for (a, out) in edges.iter().enumerate() {
        if failed[a].is_some() {
            continue;
        }
        for &b in out {
            indeg[b] += 1;
        }
    }
    let mut ready: std::collections::BTreeSet<(String, usize)> =
        (0..n).filter(|i| failed[*i].is_none() && indeg[*i] == 0).map(|i| (found[i].name.clone(), i)).collect();
    let mut order = vec![];
    while let Some(first) = ready.iter().next().cloned() {
        ready.remove(&first);
        let a = first.1;
        order.push(a);
        for &b in &edges[a] {
            indeg[b] -= 1;
            if indeg[b] == 0 {
                ready.insert((found[b].name.clone(), b));
            }
        }
    }
    let left = (0..n).filter(|i| failed[*i].is_none() && !order.contains(i)).collect();
    (order, left)
}

/// whether `to` can be reached from `from` along the edges
pub(in crate::host) fn reaches(edges: &[Vec<usize>], from: usize, to: usize) -> bool {
    let mut seen = vec![false; edges.len()];
    let mut stack = vec![from];
    while let Some(a) = stack.pop() {
        if a == to {
            return true;
        }
        if std::mem::replace(&mut seen[a], true) {
            continue;
        }
        stack.extend(edges[a].iter().copied());
    }
    false
}
