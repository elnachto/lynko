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

pub fn line(groups: &[Group], shape: Shape, at: usize) -> Line {
    let bands = bands(groups, shape);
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

pub fn line_at(groups: &[Group], shape: Shape, y: f32) -> usize {
    let bands = bands(groups, shape);
    let Some(band) = bands.iter().rev().find(|band| band.top <= y.max(0.0)) else {
        return 0;
    };
    if y < band.body {
        return band.first;
    }
    let row = ((y - band.body) / shape.cell.max(1.0)) as usize;
    band.first + band.headed() + row.min(band.rows.saturating_sub(1))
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
}
