use crate::{BlockId, MirFunction, Terminator};

/// Dominator tree and dominance frontiers for a control-flow graph with entry block 0.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub(crate) struct DomTree {
    pub(crate) num_blocks: usize,
    pub(crate) preds: Vec<Vec<BlockId>>,
    pub(crate) succs: Vec<Vec<BlockId>>,
    pub(crate) reachable: Vec<bool>,
    pub(crate) rpo: Vec<BlockId>,
    pub(crate) rpo_index: Vec<Option<usize>>,
    pub(crate) idom: Vec<Option<BlockId>>,
    pub(crate) dom_children: Vec<Vec<BlockId>>,
    dom_in: Vec<usize>,
    dom_out: Vec<usize>,
    pub(crate) frontiers: Vec<Vec<BlockId>>,
}

impl DomTree {
    pub(crate) fn from_mir(func: &MirFunction) -> Self {
        let n = func.blocks.len();
        let mut succs = vec![Vec::new(); n];
        for (idx, bb) in func.blocks.iter().enumerate() {
            match bb.terminator {
                Terminator::Goto(t) => {
                    if t < n {
                        succs[idx].push(t);
                    }
                }
                Terminator::Branch {
                    then_bb, else_bb, ..
                } => {
                    if then_bb < n {
                        succs[idx].push(then_bb);
                    }
                    if else_bb < n && else_bb != then_bb {
                        succs[idx].push(else_bb);
                    }
                }
                Terminator::Return(_) | Terminator::Unreachable | Terminator::Trap => {}
            }
        }
        Self::from_succs(n, succs)
    }

    pub(crate) fn from_succs(num_blocks: usize, succs: Vec<Vec<BlockId>>) -> Self {
        if num_blocks == 0 {
            return Self {
                num_blocks: 0,
                preds: Vec::new(),
                succs: Vec::new(),
                reachable: Vec::new(),
                rpo: Vec::new(),
                rpo_index: Vec::new(),
                idom: Vec::new(),
                dom_children: Vec::new(),
                dom_in: Vec::new(),
                dom_out: Vec::new(),
                frontiers: Vec::new(),
            };
        }

        if num_blocks == 1 {
            let has_self_loop = succs.first().is_some_and(|s| s.contains(&0));
            let clean_succs = if has_self_loop { vec![vec![0]] } else { vec![Vec::new()] };
            let preds = clean_succs.clone();
            return Self {
                num_blocks: 1,
                preds,
                succs: clean_succs,
                reachable: vec![true],
                rpo: vec![0],
                rpo_index: vec![Some(0)],
                idom: vec![None],
                dom_children: vec![Vec::new()],
                dom_in: vec![1],
                dom_out: vec![2],
                frontiers: vec![Vec::new()],
            };
        }

        // Deduplicate successors and build predecessor lists.
        let mut clean_succs = vec![Vec::new(); num_blocks];
        let mut preds = vec![Vec::new(); num_blocks];
        for (b, s_list) in succs.into_iter().enumerate() {
            for s in s_list {
                if s < num_blocks && !clean_succs[b].contains(&s) {
                    clean_succs[b].push(s);
                    preds[s].push(b);
                }
            }
        }

        // Compute postorder via iterative DFS from entry block 0.
        let mut reachable = vec![false; num_blocks];
        let mut postorder = Vec::with_capacity(num_blocks);
        let mut stack: Vec<(BlockId, usize)> = vec![(0, 0)];
        reachable[0] = true;
        while let Some((b, next_idx)) = stack.pop() {
            if next_idx < clean_succs[b].len() {
                stack.push((b, next_idx + 1));
                let s = clean_succs[b][next_idx];
                if !reachable[s] {
                    reachable[s] = true;
                    stack.push((s, 0));
                }
            } else {
                postorder.push(b);
            }
        }

        let mut rpo = postorder;
        rpo.reverse();
        let mut rpo_index = vec![None; num_blocks];
        for (idx, &b) in rpo.iter().enumerate() {
            rpo_index[b] = Some(idx);
        }

        // Cooper-Harvey-Kennedy iterative dominator algorithm.
        // Temporarily represent entry's idom as Some(0) during iteration, then clear to None.
        let mut idom: Vec<Option<BlockId>> = vec![None; num_blocks];
        idom[0] = Some(0);

        let intersect = |mut b1: BlockId, mut b2: BlockId, idom: &[Option<BlockId>]| -> BlockId {
            while b1 != b2 {
                let mut i1 = rpo_index[b1].unwrap();
                let mut i2 = rpo_index[b2].unwrap();
                while i1 > i2 {
                    b1 = idom[b1].unwrap();
                    i1 = rpo_index[b1].unwrap();
                }
                while i2 > i1 {
                    b2 = idom[b2].unwrap();
                    i2 = rpo_index[b2].unwrap();
                }
            }
            b1
        };

        let mut changed = true;
        while changed {
            changed = false;
            for &b in rpo.iter().skip(1) {
                let mut new_idom: Option<BlockId> = None;
                for &p in &preds[b] {
                    if !reachable[p] || idom[p].is_none() {
                        continue;
                    }
                    new_idom = match new_idom {
                        None => Some(p),
                        Some(cur) => Some(intersect(p, cur, &idom)),
                    };
                }
                if idom[b] != new_idom {
                    idom[b] = new_idom;
                    changed = true;
                }
            }
        }
        idom[0] = None;

        // Build dominator tree children in deterministic order.
        let mut dom_children = vec![Vec::new(); num_blocks];
        for &b in rpo.iter().skip(1) {
            if let Some(parent) = idom[b] {
                dom_children[parent].push(b);
            }
        }

        // Compute DFS entry/exit timestamps on dominator tree for O(1) dominance queries.
        let mut dom_in = vec![0usize; num_blocks];
        let mut dom_out = vec![0usize; num_blocks];
        let mut timer = 0usize;
        let mut dfs_stack: Vec<(BlockId, usize)> = vec![(0, 0)];
        dom_in[0] = {
            timer += 1;
            timer
        };
        while let Some((b, child_idx)) = dfs_stack.pop() {
            if child_idx < dom_children[b].len() {
                dfs_stack.push((b, child_idx + 1));
                let c = dom_children[b][child_idx];
                timer += 1;
                dom_in[c] = timer;
                dfs_stack.push((c, 0));
            } else {
                timer += 1;
                dom_out[b] = timer;
            }
        }

        // Compute dominance frontiers (Cooper-Harvey-Kennedy).
        let mut frontiers = vec![Vec::new(); num_blocks];
        for &b in &rpo {
            let reach_preds: Vec<BlockId> =
                preds[b].iter().copied().filter(|&p| reachable[p]).collect();
            if reach_preds.len() < 2 {
                continue;
            }
            let b_idom = idom[b];
            for p in reach_preds {
                let mut runner = Some(p);
                while runner != b_idom {
                    let Some(r) = runner else {
                        break;
                    };
                    if !frontiers[r].contains(&b) {
                        frontiers[r].push(b);
                    }
                    runner = idom[r];
                }
            }
        }
        for df in &mut frontiers {
            df.sort_unstable();
        }

        Self {
            num_blocks,
            preds,
            succs: clean_succs,
            reachable,
            rpo,
            rpo_index,
            idom,
            dom_children,
            dom_in,
            dom_out,
            frontiers,
        }
    }

    /// Returns true if block `a` dominates block `b` (both must be reachable).
    #[allow(dead_code)]
    pub(crate) fn dominates(&self, a: BlockId, b: BlockId) -> bool {
        if a >= self.num_blocks || b >= self.num_blocks {
            return false;
        }
        if !self.reachable[a] || !self.reachable[b] {
            return false;
        }
        self.dom_in[a] <= self.dom_in[b] && self.dom_out[b] <= self.dom_out[a]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diamond_cfg_dominators_and_frontiers() {
        // 0 -> 1, 2; 1 -> 3; 2 -> 3; 3 -> (exit)
        let dom = DomTree::from_succs(4, vec![vec![1, 2], vec![3], vec![3], vec![]]);
        assert_eq!(dom.idom, vec![None, Some(0), Some(0), Some(0)]);
        assert!(dom.dominates(0, 3));
        assert!(!dom.dominates(1, 3));
        assert!(!dom.dominates(2, 3));
        assert!(dom.frontiers[0].is_empty());
        assert_eq!(dom.frontiers[1], vec![3]);
        assert_eq!(dom.frontiers[2], vec![3]);
        assert!(dom.frontiers[3].is_empty());
    }

    #[test]
    fn loop_cfg_with_unreachable_block() {
        // 0 -> 1; 1 -> 2, 3; 2 -> 1; 3 -> (exit); 4 (unreachable) -> 1
        let dom = DomTree::from_succs(5, vec![vec![1], vec![2, 3], vec![1], vec![], vec![1]]);
        assert!(dom.reachable[0]);
        assert!(dom.reachable[1]);
        assert!(dom.reachable[2]);
        assert!(dom.reachable[3]);
        assert!(!dom.reachable[4]);
        assert_eq!(dom.idom, vec![None, Some(0), Some(1), Some(1), None]);
        assert_eq!(dom.frontiers[2], vec![1]);
        assert_eq!(dom.frontiers[1], vec![1]);
        assert!(dom.dominates(1, 2));
        assert!(!dom.dominates(2, 1));
    }
}
