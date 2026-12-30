use std::collections::HashMap;
use std::fs::read_to_string;

pub const MEMORY_KIND: &str = "proportional set size, including child processes";

pub fn usage(root: u32) -> (f64, f64, usize) {
    let mut parents = HashMap::new();
    let mut busy = HashMap::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Ok(id) = entry.file_name().to_string_lossy().parse::<u32>() else { continue };
        let Ok(text) = read_to_string(entry.path().join("stat")) else { continue };
        let Some((_, rest)) = text.rsplit_once(')') else { continue };
        let fields: Vec<&str> = rest.split_whitespace().collect();
        parents.insert(id, fields[1].parse::<u32>().unwrap_or(0));
        let ticks: f64 = fields[11].parse::<f64>().unwrap_or(0.0) + fields[12].parse::<f64>().unwrap_or(0.0);
        busy.insert(id, ticks / 100.0);
    }
    let family = super::family(root, &parents);
    let memory: f64 = family
        .iter()
        .filter_map(|id| read_to_string(format!("/proc/{id}/smaps_rollup")).ok())
        .filter_map(|text| {
            let line = text.lines().find(|line| line.starts_with("Pss:"))?;
            line.split_whitespace().nth(1)?.parse::<f64>().ok()
        })
        .sum();
    let time = family.iter().filter_map(|id| busy.get(id)).sum();
    (memory / 1024.0, time, family.len())
}

pub fn threads(root: u32) -> Vec<(String, f64)> {
    let mut threads = Vec::new();
    for entry in std::fs::read_dir(format!("/proc/{root}/task")).into_iter().flatten().flatten() {
        let Ok(text) = read_to_string(entry.path().join("stat")) else { continue };
        let Some((name, rest)) = text.rsplit_once(')') else { continue };
        let fields: Vec<&str> = rest.split_whitespace().collect();
        let ticks: f64 = fields[11].parse::<f64>().unwrap_or(0.0) + fields[12].parse::<f64>().unwrap_or(0.0);
        threads.push((name.replace('(', ""), ticks / 100.0));
    }
    threads
}
