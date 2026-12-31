use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Group {
    pub title: String,
    pub start: usize,
    pub count: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct Shape {
    pub columns: usize,
    pub cell: f32,
    pub head: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Line {
    pub top: f32,
    pub height: f32,
    pub title: String,
    pub start: usize,
    pub count: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Shift {
    pub x: f32,
    pub y: f32,
    pub fade: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Motion {
    pub items: HashMap<usize, Shift>,
    pub titles: HashSet<usize>,
}

impl Motion {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.titles.is_empty()
    }
}

struct Band<'a> {
    group: &'a Group,
    top: f32,
    body: f32,
    first: usize,
    rows: usize,
}

impl Band<'_> {
    fn headed(&self) -> usize {
        usize::from(!self.group.title.is_empty())
    }

    fn bottom(&self, shape: Shape) -> f32 {
        self.body + self.rows as f32 * shape.cell
    }
}

fn bands(groups: &[Group], shape: Shape) -> Vec<Band<'_>> {
    let (mut top, mut first) = (0.0, 0);
    groups
        .iter()
        .map(|group| {
            let head = if group.title.is_empty() { 0.0 } else { shape.head };
            let band = Band {
                group,
                top,
                body: top + head,
                first,
                rows: group.count.div_ceil(shape.columns.max(1)),
            };
            top = band.bottom(shape);
            first += band.rows + band.headed();
            band
        })
        .collect()
}

pub fn tall(groups: &[Group], shape: Shape) -> f32 {
    bands(groups, shape).last().map_or(0.0, |band| band.bottom(shape))
}

fn line_from(bands: &[Band<'_>], shape: Shape, at: usize) -> Line {
    let Some(band) = bands.iter().rev().find(|band| band.first <= at) else {
        return Line::default();
    };
    let inner = at - band.first;
    if inner < band.headed() {
        return Line {
            top: band.top,
            height: band.body - band.top,
            title: band.group.title.clone(),
            start: band.group.start,
            count: 0,
        };
    }
    let row = inner - band.headed();
    if row >= band.rows {
        return Line::default();
    }
    let skipped = row * shape.columns.max(1);
    Line {
        top: band.body + row as f32 * shape.cell,
        height: shape.cell,
        title: String::new(),
        start: band.group.start + skipped,
        count: (band.group.count - skipped).min(shape.columns.max(1)),
    }
}

pub fn line(groups: &[Group], shape: Shape, at: usize) -> Line {
    line_from(&bands(groups, shape), shape, at)
}

fn line_at_in(bands: &[Band<'_>], shape: Shape, y: f32) -> usize {
    let Some(band) = bands.iter().rev().find(|band| band.top <= y.max(0.0)) else {
        return 0;
    };
    if y < band.body {
        return band.first;
    }
    let row = ((y - band.body) / shape.cell.max(1.0)) as usize;
    band.first + band.headed() + row.min(band.rows.saturating_sub(1))
}

pub fn line_at(groups: &[Group], shape: Shape, y: f32) -> usize {
    line_at_in(&bands(groups, shape), shape, y)
}

pub fn hit(groups: &[Group], shape: Shape, column: usize, y: f32) -> Option<usize> {
    let bands = bands(groups, shape);
    let band = bands.iter().find(|band| y >= band.body && y < band.bottom(shape))?;
    let row = ((y - band.body) / shape.cell.max(1.0)) as usize;
    let inner = row * shape.columns.max(1) + column;
    (inner < band.group.count).then_some(band.group.start + inner)
}

fn holding<'a, 'b>(bands: &'a [Band<'b>], index: usize) -> Option<&'a Band<'b>> {
    bands.iter().rev().find(|band| band.group.start <= index)
}

pub fn top_of(groups: &[Group], shape: Shape, index: usize) -> f32 {
    let bands = bands(groups, shape);
    holding(&bands, index).map_or(0.0, |band| {
        band.body + ((index - band.group.start) / shape.columns.max(1)) as f32 * shape.cell
    })
}

pub fn lead(groups: &[Group], shape: Shape, index: usize) -> f32 {
    let bands = bands(groups, shape);
    holding(&bands, index)
        .filter(|band| index - band.group.start < shape.columns.max(1))
        .map_or(0.0, |band| band.body - band.top)
}

pub fn beside(groups: &[Group], shape: Shape, index: usize, by: i32) -> usize {
    let columns = shape.columns.max(1);
    let mut rows = Vec::new();
    let mut current = (0, 0);
    for group in groups {
        for row in 0..group.count.div_ceil(columns) {
            let start = group.start + row * columns;
            let count = (group.count - row * columns).min(columns);
            if (start..start + count).contains(&index) {
                current = (rows.len(), index - start);
            }
            rows.push((start, count));
        }
    }
    let last = rows.len().saturating_sub(1) as i64;
    let target = (current.0 as i64 + i64::from(by)).clamp(0, last) as usize;
    rows.get(target).map_or(0, |(start, count)| start + current.1.min(count - 1))
}

pub fn inside(groups: &[Group], shape: Shape, from: (f32, f32), to: (f32, f32)) -> Vec<usize> {
    let columns = shape.columns.max(1);
    let (left, right) = (from.0.min(to.0), from.0.max(to.0));
    let (high, low) = (from.1.min(to.1), from.1.max(to.1));
    if right < 0.0 || left >= columns as f32 {
        return Vec::new();
    }
    let across = left.max(0.0) as usize..(right as usize + 1).min(columns);
    let mut found = Vec::new();
    for band in bands(groups, shape) {
        if low < band.body || high >= band.bottom(shape) {
            continue;
        }
        let first = ((high - band.body).max(0.0) / shape.cell) as usize;
        let end = (((low - band.body) / shape.cell) as usize + 1).min(band.rows);
        for row in first..end {
            let inner = across.clone().map(|column| row * columns + column);
            found.extend(inner.filter(|i| *i < band.group.count).map(|i| band.group.start + i));
        }
    }
    found
}

pub fn sort_motion(
    old_groups: &[Group],
    old_order: &[usize],
    old_offset: f32,
    new_groups: &[Group],
    new_order: &[usize],
    shape: Shape,
    space: f32,
    part: f32,
    limit: f32,
    previous: &Motion,
    rest: f32,
) -> Motion {
    if new_order.is_empty() || space <= 0.0 {
        return Motion::default();
    }
    let old_bands = bands(old_groups, shape);
    let new_bands = bands(new_groups, shape);
    let new_tall = new_bands.last().map_or(0.0, |band| band.bottom(shape));
    let new_offset = old_offset.max(space - new_tall).min(0.0);
    let mut old_items = HashMap::new();
    let mut old_titles = Vec::new();
    if !old_order.is_empty() {
        let old_first = line_at_in(&old_bands, shape, -old_offset);
        let old_last = line_at_in(&old_bands, shape, space - old_offset);
        for at in old_first..=old_last {
            let line = line_from(&old_bands, shape, at);
            if !line.title.is_empty() {
                old_titles.push((line.title, line.top + old_offset));
                continue;
            }
            for column in 0..line.count {
                let row = line.start + column;
                let Some(&entry) = old_order.get(row) else { continue };
                let (extra_x, extra_y) = if rest > 0.0 {
                    previous
                        .items
                        .get(&row)
                        .map_or((0.0, 0.0), |shift| (shift.x * rest, shift.y * rest))
                } else {
                    (0.0, 0.0)
                };
                old_items.insert(entry, (column as f32 * part + extra_x, line.top + old_offset + extra_y));
            }
        }
    }
    let new_first = line_at_in(&new_bands, shape, -new_offset);
    let new_last = line_at_in(&new_bands, shape, space - new_offset);
    let mut motion = Motion::default();
    for at in new_first..=new_last {
        let line = line_from(&new_bands, shape, at);
        if !line.title.is_empty() {
            let screen_y = line.top + new_offset;
            let stayed = old_titles.iter().any(|(title, y)| *title == line.title && (y - screen_y).abs() < 0.5);
            if !stayed {
                motion.titles.insert(at);
            }
            continue;
        }
        for column in 0..line.count {
            let row = line.start + column;
            let Some(&entry) = new_order.get(row) else { continue };
            let new_x = column as f32 * part;
            let new_y = line.top + new_offset;
            let shift = match old_items.get(&entry) {
                Some(&(old_x, old_y)) => {
                    let (dx, dy) = (old_x - new_x, old_y - new_y);
                    let dist = dx.hypot(dy);
                    if dist < 0.5 {
                        continue;
                    }
                    if dist > limit {
                        Shift { x: 0.0, y: 0.0, fade: true }
                    } else {
                        Shift { x: dx, y: dy, fade: false }
                    }
                }
                None => Shift { x: 0.0, y: 0.0, fade: true },
            };
            motion.items.insert(row, shift);
        }
    }
    motion
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(title: &str, start: usize, count: usize) -> Group {
        Group {
            title: title.into(),
            start,
            count,
        }
    }

    const GRID: Shape = Shape {
        columns: 3,
        cell: 100.0,
        head: 30.0,
    };

    #[test]
    fn every_item_is_found_where_it_is_drawn() {
        let groups = [group("a", 0, 4), group("b", 4, 1), group("c", 5, 7)];
        assert_eq!(tall(&groups, GRID), 3.0 * 30.0 + 6.0 * 100.0);
        let mut seen = Vec::new();
        for at in 0..9 {
            let line = line(&groups, GRID, at);
            assert_eq!(line_at(&groups, GRID, line.top + 1.0), at);
            for column in 0..line.count {
                let index = line.start + column;
                assert_eq!(hit(&groups, GRID, column, line.top + 50.0), Some(index));
                assert_eq!(top_of(&groups, GRID, index), line.top);
                seen.push(index);
            }
        }
        assert_eq!(seen, (0..12).collect::<Vec<_>>());
        assert_eq!(hit(&groups, GRID, 0, 10.0), None);
        assert_eq!(hit(&groups, GRID, 2, 180.0), None);
        assert_eq!((lead(&groups, GRID, 4), lead(&groups, GRID, 9)), (30.0, 0.0));
    }

    #[test]
    fn a_plain_list_has_no_titles() {
        let groups = [group("", 0, 5)];
        let list = Shape {
            columns: 1,
            cell: 36.0,
            head: 34.0,
        };
        assert_eq!(tall(&groups, list), 180.0);
        assert_eq!(line(&groups, list, 3).start, 3);
        assert_eq!(hit(&groups, list, 0, 179.0), Some(4));
        assert_eq!(line(&groups, list, 5), Line::default());
        assert_eq!(tall(&[], list), 0.0);
        assert_eq!(inside(&groups, list, (0.9, 40.0), (0.1, 110.0)), [1, 2, 3]);
    }

    #[test]
    fn arrows_jump_over_titles() {
        let groups = [group("a", 0, 4), group("b", 4, 1), group("c", 5, 7)];
        assert_eq!(beside(&groups, GRID, 2, 1), 3);
        assert_eq!(beside(&groups, GRID, 3, 1), 4);
        assert_eq!(beside(&groups, GRID, 7, -1), 4);
        assert_eq!(beside(&groups, GRID, 0, -1), 0);
        assert_eq!(beside(&groups, GRID, 6, 50), 11);
    }

    #[test]
    fn the_rectangle_ignores_titles() {
        let groups = [group("a", 0, 4), group("b", 4, 4)];
        assert_eq!(inside(&groups, GRID, (0.5, 0.0), (1.5, 20.0)), Vec::<usize>::new());
        assert_eq!(inside(&groups, GRID, (0.5, 140.0), (1.5, 270.0)), [3, 4, 5]);
        assert_eq!(inside(&groups, GRID, (-2.0, 0.0), (-1.0, 900.0)), Vec::<usize>::new());
    }

    #[test]
    fn sort_motion_matches_items_by_entry_in_table_and_grid() {
        let list = Shape {
            columns: 1,
            cell: 34.0,
            head: 38.0,
        };
        let groups = [group("", 0, 3)];
        let motion = sort_motion(&groups, &[10, 20, 30], 0.0, &groups, &[30, 20, 10], list, 300.0, 500.0, 300.0, &Motion::default(), 0.0);
        assert_eq!(motion.items.get(&0), Some(&Shift { x: 0.0, y: 68.0, fade: false }));
        assert_eq!(motion.items.get(&1), None);
        assert_eq!(motion.items.get(&2), Some(&Shift { x: 0.0, y: -68.0, fade: false }));

        let grid_groups = [group("", 0, 6)];
        let grid_motion = sort_motion(&grid_groups, &[0, 1, 2, 3, 4, 5], 0.0, &grid_groups, &[5, 4, 3, 2, 1, 0], GRID, 300.0, 150.0, 500.0, &Motion::default(), 0.0);
        assert_eq!(grid_motion.items.get(&0), Some(&Shift { x: 300.0, y: 100.0, fade: false }));
        assert_eq!(grid_motion.items.get(&5), Some(&Shift { x: -300.0, y: -100.0, fade: false }));
    }

    #[test]
    fn sort_motion_fades_offscreen_and_long_jumps_and_ignores_offscreen_rows() {
        let list = Shape {
            columns: 1,
            cell: 34.0,
            head: 38.0,
        };
        let count = 20_000;
        let groups = [group("", 0, count)];
        let old_order: Vec<usize> = (0..count).collect();
        let new_order: Vec<usize> = (0..count).rev().collect();
        let motion = sort_motion(&groups, &old_order, 0.0, &groups, &new_order, list, 120.0, 500.0, 120.0, &Motion::default(), 0.0);
        assert!(motion.items.len() <= 5);
        for row in 0..motion.items.len() {
            assert_eq!(motion.items.get(&row), Some(&Shift { x: 0.0, y: 0.0, fade: true }));
        }
        assert_eq!(motion.items.get(&1000), None);

        let small = [group("", 0, 10)];
        let order_a: Vec<usize> = (0..10).collect();
        let order_b: Vec<usize> = (0..10).rev().collect();
        let limited = sort_motion(&small, &order_a, 0.0, &small, &order_b, list, 400.0, 500.0, 150.0, &Motion::default(), 0.0);
        assert_eq!(limited.items.get(&0), Some(&Shift { x: 0.0, y: 0.0, fade: true }));
        assert_eq!(limited.items.get(&4), Some(&Shift { x: 0.0, y: 34.0, fade: false }));
    }

    #[test]
    fn sort_motion_tracks_titles_clamped_offset_and_mid_flight_resort() {
        let list = Shape {
            columns: 1,
            cell: 34.0,
            head: 38.0,
        };
        let old_groups = [group("Folders", 0, 1), group("A", 1, 2)];
        let new_groups = [group("Folders", 0, 1), group("Z", 1, 2)];
        let first = sort_motion(&old_groups, &[0, 1, 2], 0.0, &new_groups, &[0, 2, 1], list, 300.0, 500.0, 300.0, &Motion::default(), 0.0);
        assert!(!first.titles.contains(&0));
        assert!(first.titles.contains(&2));
        assert_eq!(first.items.get(&1), Some(&Shift { x: 0.0, y: 34.0, fade: false }));

        let second = sort_motion(&new_groups, &[0, 2, 1], 0.0, &old_groups, &[0, 1, 2], list, 300.0, 500.0, 300.0, &first, 0.5);
        assert_eq!(second.items.get(&1), Some(&Shift { x: 0.0, y: 17.0, fade: false }));
        assert_eq!(second.items.get(&2), Some(&Shift { x: 0.0, y: -17.0, fade: false }));

        let taller = [group("A", 0, 3), group("B", 3, 3)];
        let shorter = [group("", 0, 6)];
        let clamped = sort_motion(&taller, &[0, 1, 2, 3, 4, 5], -100.0, &shorter, &[0, 1, 2, 3, 4, 5], list, 180.0, 500.0, 300.0, &Motion::default(), 0.0);
        assert_eq!(clamped.items.get(&5), None);
    }
}
