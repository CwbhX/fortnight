//! The manual order of a day's tasks (`Task::position`), shared by the
//! Today and Week tabs: what dropping a card between two others writes.

use crate::domain::{Task, TaskId};

/// The positions to write so that `task` sits at `index` among `others`:
/// the list it was dropped into, as shown (by position, then id) and
/// without `task`. Usually just `task`'s own, between its new neighbours,
/// so no other task moves against the ones shown elsewhere (another day, or
/// another section). Only where there is no room between them (equal
/// positions) are the list's own positions spread out.
///
/// Empty when nothing has to be written: `others` is empty.
pub fn place(task: &Task, others: &[&Task], index: usize) -> Vec<(TaskId, f64)> {
    let index = index.min(others.len());
    let before = index.checked_sub(1).map(|i| others[i].position);
    let after = others.get(index).map(|t| t.position);
    let position = match (before, after) {
        (None, None) => return Vec::new(),
        (None, Some(after)) => after - 1.0,
        (Some(before), None) => before + 1.0,
        (Some(before), Some(after)) => {
            let middle = before + (after - before) / 2.0;
            if middle <= before || middle >= after {
                return spread(task, others, index);
            }
            middle
        }
    };
    vec![(task.id, position)]
}

/// The list with `task` at `index`, over the positions its tasks already
/// have, moved apart where they are equal. Only what changes.
fn spread(task: &Task, others: &[&Task], index: usize) -> Vec<(TaskId, f64)> {
    let mut list = others.to_vec();
    list.insert(index, task);
    let mut positions: Vec<f64> = list.iter().map(|t| t.position).collect();
    positions.sort_by(f64::total_cmp);
    for i in 1..positions.len() {
        if positions[i] <= positions[i - 1] {
            positions[i] = positions[i - 1] + 1.0;
        }
    }
    list.iter()
        .zip(positions)
        .filter(|(t, position)| t.position != *position)
        .map(|(t, position)| (t.id, position))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(id: TaskId, position: f64) -> Task {
        Task {
            id,
            position,
            ..Task::default()
        }
    }

    #[test]
    fn a_drop_writes_only_the_moved_task() {
        let (a, b, c) = (at(1, 10.0), at(2, 11.0), at(3, 40.0));
        assert_eq!(place(&c, &[&a, &b], 0), [(3, 9.0)]);
        assert_eq!(place(&c, &[&a, &b], 1), [(3, 10.5)]);
        assert_eq!(place(&a, &[&b, &c], 2), [(1, 41.0)]);
        assert_eq!(place(&a, &[], 0), []);
    }

    #[test]
    fn equal_positions_are_spread_so_the_drop_shows() {
        let tasks = [at(1, 5.0), at(2, 5.0), at(3, 5.0), at(4, 9.0)];
        let [a, b, c, d] = &tasks;
        // d between a and b.
        let writes = place(d, &[a, b, c], 1);
        let mut after = tasks.to_vec();
        for (id, position) in writes {
            after.iter_mut().find(|t| t.id == id).unwrap().position = position;
        }
        after.sort_by(|a, b| a.position.total_cmp(&b.position).then(a.id.cmp(&b.id)));
        assert_eq!(after.iter().map(|t| t.id).collect::<Vec<_>>(), [1, 4, 2, 3]);
        assert!(after.windows(2).all(|w| w[0].position < w[1].position));
    }

    #[test]
    fn neighbours_too_close_to_split_are_spread() {
        let a = at(1, 1.0);
        let b = at(2, 1.0 + f64::EPSILON);
        let writes = place(&at(3, 7.0), &[&a, &b], 1);
        assert!(writes.iter().any(|(id, _)| *id == 2), "{writes:?}");
    }
}
