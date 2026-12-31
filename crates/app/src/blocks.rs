pub fn layout(sizes: &[u64], ratio: f32) -> Vec<[f32; 4]> {
    let total: f64 = sizes.iter().map(|size| *size as f64).sum();
    if total <= 0.0 {
        return Vec::new();
    }
    let areas: Vec<f32> = sizes.iter().map(|size| (*size as f64 / total) as f32 * ratio).collect();
    let (mut x, mut y, mut width, mut height) = (0.0, 0.0, ratio, 1.0_f32);
    let mut blocks = Vec::with_capacity(areas.len());
    let mut from = 0;
    while from < areas.len() {
        let side = width.min(height).max(f32::EPSILON);
        let mut to = from + 1;
        while to < areas.len() && worst(&areas[from..=to], side) <= worst(&areas[from..to], side) {
            to += 1;
        }
        let row: f32 = areas[from..to].iter().sum();
        let depth = row / side;
        let mut along = 0.0;
        for area in &areas[from..to] {
            let length = area / depth.max(f32::EPSILON);
            blocks.push(if width >= height {
                [x / ratio, y + along, depth / ratio, length]
            } else {
                [(x + along) / ratio, y, length / ratio, depth]
            });
            along += length;
        }
        if width >= height {
            x += depth;
            width -= depth;
        } else {
            y += depth;
            height -= depth;
        }
        from = to;
    }
    blocks
}

fn worst(areas: &[f32], side: f32) -> f32 {
    let sum: f32 = areas.iter().sum();
    let most = areas.iter().copied().fold(0.0, f32::max);
    let least = areas.iter().copied().fold(f32::MAX, f32::min).max(f32::EPSILON);
    let (side, sum) = (side * side, (sum * sum).max(f32::EPSILON));
    (side * most / sum).max(sum / (side * least))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_fill_the_space_in_proportion() {
        let sizes = [60, 25, 10, 3, 1, 1];
        let blocks = layout(&sizes, 3.0);
        assert_eq!(blocks.len(), 6);
        for (size, [x, y, width, height]) in sizes.iter().zip(&blocks) {
            assert!((width * height - *size as f32 / 100.0).abs() < 0.001);
            assert!(*x >= -0.001 && *y >= -0.001 && x + width < 1.001 && y + height < 1.001);
        }
        assert!(layout(&[], 2.0).is_empty() && layout(&[0, 0], 2.0).is_empty());
    }
}
