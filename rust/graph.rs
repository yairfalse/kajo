//! The graph beside a list of commits, laid out by Kajo rather than read
//! from `git log --graph`: each row gets one `plugin::Graph` cell with its
//! node, the lines that come down into it, the lines it sends down to its
//! parents and the lines that pass by. Lanes keep their column for their
//! whole length, so a line only bends where a branch starts or joins, and
//! each lane keeps one tone, which the desktops draw in the theme's lane
//! colours. Any plugin can send the same cells.

use crate::plugin::{Graph, Lane, GRAPH_TONES};

/// One commit of the list, newest first, as `git log --topo-order` gives
/// them: its ID and its parents' IDs.
pub struct Commit<'a> {
    pub id: &'a str,
    pub parents: &'a [String],
}

/// A lane: the commit it waits for, its tone, and whether it has started:
/// a lane reserved for a commit further down draws nothing until then.
#[derive(Clone, Copy)]
struct Open<'a> {
    waits_for: &'a str,
    tone: u8,
    started: bool,
}

/// The graph cell of each commit. At most `columns` lanes are drawn; a lane
/// at or past that column is left out of the cell and counted in `more`, so
/// a wide graph narrows instead of breaking.
pub fn layout(commits: &[Commit<'_>], columns: usize) -> Vec<Graph> {
    layout_from(commits, columns, None)
}

/// `layout`, with the lane of commit `first` (such as HEAD) opened before
/// any row, so it takes column 0 and the first tone even when other tips
/// are newer.
pub fn layout_from<'a>(
    commits: &[Commit<'a>],
    columns: usize,
    first: Option<&'a str>,
) -> Vec<Graph> {
    lay_out(commits, columns, first, true)
}

/// `layout` for a few tips that share their parents, such as branches in
/// progress and their base: a lane keeps its own column down to its parent
/// and meets the others there, instead of joining the first lane that waits
/// for the same commit. Joined early, independent branches would share one
/// line and read as a chain.
pub fn layout_meeting_at_parents(commits: &[Commit<'_>], columns: usize) -> Vec<Graph> {
    lay_out(commits, columns, None, false)
}

fn lay_out<'a>(
    commits: &[Commit<'a>],
    columns: usize,
    first: Option<&'a str>,
    join_early: bool,
) -> Vec<Graph> {
    let mut lanes: Vec<Option<Open<'a>>> = Vec::new();
    let mut tones = (0..GRAPH_TONES).cycle();
    if let Some(first) = first.filter(|first| commits.iter().any(|commit| commit.id == *first)) {
        let tone = tones.next().unwrap_or(0);
        lanes.push(Some(Open {
            waits_for: first,
            tone,
            started: false,
        }));
    }
    let mut cells = Vec::with_capacity(commits.len());
    for commit in commits {
        // Every lane that waits for this commit comes down into its node.
        let into: Vec<usize> = lanes
            .iter()
            .enumerate()
            .filter(|(_, lane)| lane.is_some_and(|lane| lane.waits_for == commit.id))
            .map(|(column, _)| column)
            .collect();
        let (column, tone) = match into.first() {
            Some(&column) => (column, lanes[column].map_or(0, |lane| lane.tone)),
            // A branch tip: a new lane, in the first free column.
            None => (free(&lanes), tones.next().unwrap_or(0)),
        };
        // A reserved lane that has not started brings no line from above.
        let up = into
            .iter()
            .filter(|&&from| lanes[from].is_some_and(|lane| lane.started))
            .map(|&from| lane(from, lanes[from].map_or(tone, |lane| lane.tone)))
            .collect();
        for &from in &into {
            lanes[from] = None;
        }
        // The other open lanes pass by.
        let pass = open(&lanes);
        // The first parent continues this lane, unless a lane further left
        // already waits for it, so the first-parent line stays to the left;
        // a later parent joins any lane that waits for it, or starts one.
        let mut down = Vec::new();
        for (index, parent) in commit.parents.iter().enumerate() {
            let waiting = lanes
                .iter()
                .position(|lane| lane.is_some_and(|lane| lane.waits_for == parent))
                .filter(|&to| join_early && (index > 0 || to < column));
            let (to, to_tone) = match waiting {
                Some(to) => {
                    // Joining a reserved lane starts it: the line runs on.
                    if let Some(open) = lanes[to].as_mut() {
                        open.started = true;
                    }
                    (to, lanes[to].map_or(tone, |lane| lane.tone))
                }
                None if index == 0 => {
                    put(&mut lanes, column, parent, tone);
                    (column, tone)
                }
                None => {
                    let to = free_except(&lanes, column);
                    let to_tone = tones.next().unwrap_or(0);
                    put(&mut lanes, to, parent, to_tone);
                    (to, to_tone)
                }
            };
            down.push(lane(to, to_tone));
        }
        while lanes.last().is_some_and(Option::is_none) {
            lanes.pop();
        }
        let mut cell = Graph {
            node: Some(lane(column, tone)),
            up,
            down,
            pass,
            more: 0,
        };
        narrow(&mut cell, &lanes, columns);
        cells.push(cell);
    }
    cells
}

fn lane(column: usize, tone: u8) -> Lane {
    Lane {
        col: u8::try_from(column).unwrap_or(u8::MAX),
        tone,
    }
}

fn open(lanes: &[Option<Open<'_>>]) -> Vec<Lane> {
    lanes
        .iter()
        .enumerate()
        .filter_map(|(column, open)| {
            open.filter(|open| open.started)
                .map(|open| lane(column, open.tone))
        })
        .collect()
}

fn free(lanes: &[Option<Open<'_>>]) -> usize {
    lanes
        .iter()
        .position(Option::is_none)
        .unwrap_or(lanes.len())
}

/// The first free column other than `taken`, which this row's node holds.
fn free_except(lanes: &[Option<Open<'_>>], taken: usize) -> usize {
    (0..)
        .find(|&column| column != taken && lanes.get(column).is_none_or(Option::is_none))
        .unwrap_or(lanes.len())
}

fn put<'a>(lanes: &mut Vec<Option<Open<'a>>>, column: usize, waits_for: &'a str, tone: u8) {
    if lanes.len() <= column {
        lanes.resize(column + 1, None);
    }
    lanes[column] = Some(Open {
        waits_for,
        tone,
        started: true,
    });
}

/// Leave out every line at or past `columns`, and count the lanes left out.
fn narrow(cell: &mut Graph, lanes: &[Option<Open<'_>>], columns: usize) {
    let shown = |lane: &Lane| usize::from(lane.col) < columns;
    cell.node = cell.node.filter(shown);
    cell.up.retain(shown);
    cell.down.retain(shown);
    cell.pass.retain(shown);
    let hidden = lanes
        .iter()
        .skip(columns)
        .filter(|lane| lane.is_some())
        .count();
    cell.more = u32::try_from(hidden).unwrap_or(u32::MAX);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Commits from `(id, parents)` pairs, newest first.
    fn graph(history: &[(&str, &[&str])], columns: usize) -> Vec<Graph> {
        let owned: Vec<(String, Vec<String>)> = history
            .iter()
            .map(|(id, parents)| {
                (
                    id.to_string(),
                    parents.iter().map(|parent| parent.to_string()).collect(),
                )
            })
            .collect();
        let commits: Vec<Commit<'_>> = owned
            .iter()
            .map(|(id, parents)| Commit { id, parents })
            .collect();
        layout(&commits, columns)
    }

    fn at(col: u8, tone: u8) -> Lane {
        Lane { col, tone }
    }

    #[test]
    fn a_straight_history_is_one_lane_in_one_tone() {
        let cells = graph(&[("c", &["b"]), ("b", &["a"]), ("a", &[])], 16);
        assert_eq!(cells[0].node, Some(at(0, 0)));
        assert!(cells[0].up.is_empty(), "a tip has nothing above it");
        assert_eq!(cells[0].down, [at(0, 0)]);
        assert_eq!(cells[1].up, [at(0, 0)]);
        assert_eq!(cells[1].down, [at(0, 0)]);
        assert_eq!(cells[2].up, [at(0, 0)]);
        assert!(cells[2].down.is_empty(), "a root has nothing below it");
        assert!(cells
            .iter()
            .all(|cell| cell.pass.is_empty() && cell.more == 0));
    }

    #[test]
    fn a_merge_opens_a_lane_in_a_new_tone_that_joins_where_the_histories_meet() {
        // m merges b into a; both come from o.
        let cells = graph(
            &[("m", &["a", "b"]), ("a", &["o"]), ("b", &["o"]), ("o", &[])],
            16,
        );
        assert_eq!(cells[0].node, Some(at(0, 0)));
        assert_eq!(cells[0].down, [at(0, 0), at(1, 1)]);
        // a continues the first lane while the merged one passes by.
        assert_eq!(cells[1].node, Some(at(0, 0)));
        assert_eq!(cells[1].pass, [at(1, 1)]);
        // b sits in its own lane and bends into the lane already waiting
        // for o, in that lane's tone.
        assert_eq!(cells[2].node, Some(at(1, 1)));
        assert_eq!(cells[2].up, [at(1, 1)]);
        assert_eq!(cells[2].pass, [at(0, 0)]);
        assert_eq!(cells[2].down, [at(0, 0)]);
        // o closes with one line coming in.
        assert_eq!(cells[3].up, [at(0, 0)]);
        assert!(cells[3].pass.is_empty());
    }

    #[test]
    fn two_tips_on_one_parent_each_get_a_lane_and_meet_at_it() {
        let cells = graph(&[("x", &["p"]), ("y", &["p"]), ("p", &[])], 16);
        assert_eq!(cells[0].node, Some(at(0, 0)));
        // The second tip starts a lane in the next tone and bends into the
        // lane that already waits for p.
        assert_eq!(cells[1].node, Some(at(1, 1)));
        assert!(cells[1].up.is_empty());
        assert_eq!(cells[1].pass, [at(0, 0)]);
        assert_eq!(cells[1].down, [at(0, 0)]);
        assert_eq!(cells[2].up, [at(0, 0)]);
    }

    #[test]
    fn a_freed_column_is_used_again_and_lanes_never_move() {
        // b ends its lane at o; the next tip, t, takes column 1 again.
        let cells = graph(
            &[
                ("m", &["a", "b"]),
                ("b", &["o"]),
                ("a", &["o"]),
                ("o", &["r"]),
                ("t", &["r"]),
                ("r", &[]),
            ],
            16,
        );
        assert_eq!(cells[1].node, Some(at(1, 1)));
        // a, the first parent of the merge, keeps column 0 although b's lane
        // waits for o too: the two meet at o, in column 0.
        assert_eq!(cells[2].down, [at(0, 0)]);
        assert_eq!(cells[3].up, [at(0, 0), at(1, 1)]);
        assert_eq!(cells[3].node, Some(at(0, 0)));
        assert_eq!(cells[4].node, Some(at(1, 2)), "a new tip, a new tone");
        for cell in &cells {
            for line in &cell.pass {
                assert!(line.col <= 1, "{cell:?}");
            }
        }
    }

    #[test]
    fn a_graph_wider_than_its_columns_narrows_and_counts_what_it_left_out() {
        // Five tips on one root, drawn in three columns.
        let cells = graph(
            &[
                ("a", &["r"]),
                ("b", &["r"]),
                ("c", &["r"]),
                ("d", &["r"]),
                ("e", &["r"]),
                ("r", &[]),
            ],
            3,
        );
        // Each tip bends into lane 0, which waits for r, so no lane stays
        // open past column 0: nothing is left out.
        assert!(cells.iter().all(|cell| cell.more == 0), "{cells:?}");
        // Five merges into one commit keep five lanes open at once.
        let cells = graph(
            &[
                ("m", &["a", "b", "c", "d", "e"]),
                ("a", &["r"]),
                ("b", &["r"]),
                ("c", &["r"]),
                ("d", &["r"]),
                ("e", &["r"]),
                ("r", &[]),
            ],
            3,
        );
        assert_eq!(cells[0].down, [at(0, 0), at(1, 1), at(2, 2)]);
        assert_eq!(cells[0].more, 2, "lanes 3 and 4 are left out");
        let wide = &cells[4]; // d, in column 3
        assert_eq!(wide.node, None, "its node is past the columns");
        assert!(wide.pass.iter().all(|line| line.col < 3), "{wide:?}");
        assert!(wide.more > 0);
        assert!(cells
            .iter()
            .flat_map(|cell| cell.up.iter().chain(&cell.down))
            .all(|line| line.col < 3));
    }

    #[test]
    fn the_first_commit_named_keeps_column_0_under_newer_tips() {
        let owned: Vec<(String, Vec<String>)> =
            [("new", vec!["r"]), ("here", vec!["r"]), ("r", vec![])]
                .iter()
                .map(|(id, parents)| {
                    (
                        id.to_string(),
                        parents.iter().map(|p| p.to_string()).collect(),
                    )
                })
                .collect();
        let commits: Vec<Commit<'_>> = owned
            .iter()
            .map(|(id, parents)| Commit { id, parents })
            .collect();
        let cells = layout_from(&commits, 16, Some("here"));
        // The newer tip takes column 1; column 0 waits for `here` but draws
        // nothing above it, since nothing above it leads there.
        assert_eq!(cells[0].node, Some(at(1, 1)));
        assert!(cells[0].pass.is_empty(), "{:?}", cells[0]);
        assert_eq!(cells[1].node, Some(at(0, 0)));
        assert!(cells[1].up.is_empty(), "{:?}", cells[1]);
        // Its line starts at `here` and meets the newer tip's at r.
        assert_eq!(cells[1].pass, [at(1, 1)]);
        assert_eq!(cells[2].up, [at(0, 0), at(1, 1)]);
        // A branch built on `here` sends its line into the reserved lane,
        // which starts there and runs down to `here`.
        let owned: Vec<(String, Vec<String>)> =
            [("child", vec!["here"]), ("here", vec!["r"]), ("r", vec![])]
                .iter()
                .map(|(id, parents)| {
                    (
                        id.to_string(),
                        parents.iter().map(|p| p.to_string()).collect(),
                    )
                })
                .collect();
        let child: Vec<Commit<'_>> = owned
            .iter()
            .map(|(id, parents)| Commit { id, parents })
            .collect();
        let cells = layout_from(&child, 16, Some("here"));
        assert_eq!(cells[0].node, Some(at(1, 1)));
        assert_eq!(cells[0].down, [at(0, 0)]);
        assert_eq!(cells[1].node, Some(at(0, 0)));
        assert_eq!(cells[1].up, [at(0, 0)], "the line reaches here");
        // A commit that is not in the list changes nothing.
        assert_eq!(
            layout_from(&commits, 16, Some("gone")),
            layout(&commits, 16)
        );
    }

    #[test]
    fn lanes_that_meet_at_their_parent_keep_their_own_column_until_it() {
        // Three tips on one base: joined early, they would share one line
        // and read as a chain; here each keeps a column down to the base.
        let owned: Vec<(String, Vec<String>)> = [
            ("a", vec!["r"]),
            ("b", vec!["r"]),
            ("c", vec!["r"]),
            ("r", vec![]),
        ]
        .iter()
        .map(|(id, parents)| {
            (
                id.to_string(),
                parents.iter().map(|p| p.to_string()).collect(),
            )
        })
        .collect();
        let commits: Vec<Commit<'_>> = owned
            .iter()
            .map(|(id, parents)| Commit { id, parents })
            .collect();
        let cells = layout_meeting_at_parents(&commits, 16);
        assert_eq!(cells[0].down, [at(0, 0)]);
        assert_eq!(cells[1].node, Some(at(1, 1)));
        assert_eq!(cells[1].down, [at(1, 1)]);
        assert_eq!(cells[1].pass, [at(0, 0)]);
        assert_eq!(cells[2].node, Some(at(2, 2)));
        assert_eq!(cells[2].pass, [at(0, 0), at(1, 1)]);
        assert_eq!(cells[3].up, [at(0, 0), at(1, 1), at(2, 2)]);
        assert_eq!(cells[3].node, Some(at(0, 0)));
        // A stacked tip still joins its own parent.
        let owned: Vec<(String, Vec<String>)> =
            [("top", vec!["mid"]), ("mid", vec!["r"]), ("r", vec![])]
                .iter()
                .map(|(id, parents)| {
                    (
                        id.to_string(),
                        parents.iter().map(|p| p.to_string()).collect(),
                    )
                })
                .collect();
        let commits: Vec<Commit<'_>> = owned
            .iter()
            .map(|(id, parents)| Commit { id, parents })
            .collect();
        let cells = layout_meeting_at_parents(&commits, 16);
        assert!(
            cells
                .iter()
                .all(|cell| cell.node.map(|node| node.col) == Some(0)),
            "{cells:?}"
        );
    }

    #[test]
    fn tones_cycle_through_the_lane_colours() {
        let history: Vec<(String, Vec<String>)> = (0..9)
            .map(|index| (format!("t{index}"), vec!["r".to_string()]))
            .chain(std::iter::once(("r".to_string(), vec![])))
            .collect();
        let commits: Vec<Commit<'_>> = history
            .iter()
            .map(|(id, parents)| Commit { id, parents })
            .collect();
        let cells = layout(&commits, 16);
        let tones: Vec<u8> = cells[..9]
            .iter()
            .map(|cell| cell.node.unwrap().tone)
            .collect();
        assert_eq!(tones, [0, 1, 2, 3, 4, 5, 0, 1, 2]);
    }
}
