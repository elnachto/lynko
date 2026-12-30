use lynko_core::{volume, Adjustment, Drive, History, Index, Opening, Options};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

const LIMIT: usize = 20;
const NO_ADJUST: &str = "--no-adjust";
const REINDEX: &str = "--reindex";
const IDLE_AFTER: Duration = Duration::from_secs(60);

fn main() -> ExitCode {
    let mut origins: Vec<String> = std::env::args().skip(1).collect();
    let options = Options {
        data: data_folder(),
        adjust: !origins.iter().any(|a| a == NO_ADJUST),
        reindex: origins.iter().any(|a| a == REINDEX),
    };
    origins.retain(|a| a != NO_ADJUST && a != REINDEX);
    if origins.is_empty() {
        origins = volume::fixed_drives();
    }

    let clock = Instant::now();
    let loads: Vec<_> = std::thread::scope(|scope| {
        let threads: Vec<_> = origins
            .iter()
            .map(|origin| scope.spawn(|| load_drive(origin, &options)))
            .collect();
        threads.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    let mut drives = Vec::new();
    for (origin, loaded) in origins.iter().zip(loads) {
        match loaded {
            Ok((drive, opening)) => {
                introduce(&opening);
                drives.push(drive);
            }
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                eprintln!("{origin} needs permission: open the terminal as administrator.");
            }
            Err(e) => eprintln!("{origin} could not be indexed: {e}"),
        }
    }
    if drives.is_empty() {
        return ExitCode::FAILURE;
    }

    println!("Ready in {:.2} s\n", clock.elapsed().as_secs_f64());
    help();
    let drives = Arc::new(drives);
    let caretaker = Arc::clone(&drives);
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(5));
        for drive in caretaker.iter() {
            drive.go_idle(IDLE_AFTER);
            drive.maintain(IDLE_AFTER);
        }
    });
    let mut line = String::new();
    loop {
        print!("\n> ");
        let _ = io::stdout().flush();
        line.clear();
        match io::stdin().lock().read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let text = line.trim();
        let (command, rest) = text.split_once(' ').unwrap_or((text, ""));
        let rest = rest.trim();
        if command == ":quit" {
            break;
        }
        if command.is_empty() {
            continue;
        }
        let catalogs: Vec<_> = std::thread::scope(|scope| {
            let threads: Vec<_> = drives
                .iter()
                .map(|drive| scope.spawn(|| drive.acquire()))
                .collect();
            threads.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        for error in catalogs.iter().filter_map(|u| u.as_ref().err()) {
            println!("Warning: a drive could not be read: {error}");
        }
        let catalogs: Vec<_> = catalogs.into_iter().flatten().collect();
        for catalog in &catalogs {
            if let Some(notice) = catalog.write().ok().and_then(|mut u| u.notice.take()) {
                println!("Warning: {notice}");
            }
        }
        let opened_catalogs: Vec<_> = catalogs.iter().filter_map(|u| u.read().ok()).collect();
        let indexes: Vec<&Index> = opened_catalogs.iter().map(|u| &u.index).collect();
        let histories: Vec<&History> = opened_catalogs.iter().map(|u| &u.history).collect();
        match command {
            ":help" => help(),
            ":largest" => largest(&indexes),
            ":space" => space(&indexes, rest.trim_matches('"')),
            ":deleted" => deletions(&histories, rest),
            _ if command.starts_with(':') => println!("Unknown command {command}. Try :help"),
            _ => search(&indexes, &histories, text),
        }
    }
    for drive in drives.iter() {
        drive.go_idle(Duration::ZERO);
    }
    ExitCode::SUCCESS
}

fn data_folder() -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Lynko");
    match std::fs::create_dir_all(&path) {
        Ok(()) => Some(path),
        Err(e) => {
            eprintln!("History will not be saved: {e}");
            None
        }
    }
}

fn load_drive(origin: &str, options: &Options) -> io::Result<(Drive, Opening)> {
    let clock = Instant::now();
    let (drive, opening) = Drive::open(origin, options)?;
    if let Ok(catalog) = opening.catalog.read() {
        let index = &catalog.index;
        println!(
            "{} {} items in {:.2} s ({}, memory {})",
            index.label(),
            index.count(),
            clock.elapsed().as_secs_f64(),
            if opening.from_snapshot {
                "saved index".to_string()
            } else {
                format!("MFT {}", human_size(index.mft_bytes))
            },
            human_size(index.memory() as u64),
        );
    }
    Ok((drive, opening))
}

fn introduce(opening: &Opening) {
    let Ok(catalog) = opening.catalog.read() else {
        return;
    };
    let name = catalog.index.label();
    if catalog.index.damaged > 0 {
        println!(
            "{name} skipped {} unreadable records",
            catalog.index.damaged
        );
    }
    if let Some(e) = &opening.journal_error {
        println!("{name} has no live updates or deletion memory: {e}");
        if matches!(e.raw_os_error(), Some(1178 | 1179)) {
            println!("To enable them: fsutil usn createjournal m=268435456 a=33554432 {name}");
        }
        return;
    }
    match opening.adjustment {
        Some(Adjustment::Enabled) => {
            println!("{name} enabled the Windows change journal (up to 256 MB of disk)")
        }
        Some(Adjustment::Enlarged) => {
            println!("{name} enlarged the Windows change journal to 256 MB of disk")
        }
        None => {}
    }
    print!("{name} is live, {} remembered", catalog.history.count());
    match opening.since {
        Some(since) if opening.recovered > 0 => println!(
            " ({} recovered from the Windows journal since {})",
            opening.recovered,
            moment(since)
        ),
        _ => println!(),
    }
}

fn help() {
    println!("Type part of a name to search. Example: network report ext:pdf");
    println!(":deleted [text]  latest deletions, or the ones that match");
    println!(":space [path]    what takes the most space in a folder");
    println!(":largest         the files that take the most space");
    println!(":quit            close Lynko");
}

fn search(indexes: &[&Index], histories: &[&History], text: &str) {
    let clock = Instant::now();
    let mut total = 0;
    let mut merged = Vec::new();
    for index in indexes {
        let outcome = index.search(text, LIMIT);
        total += outcome.total;
        merged.extend(outcome.best.into_iter().map(|a| (a, *index)));
    }
    merged.sort_by_key(|(a, _)| a.rank);
    merged.truncate(LIMIT);
    let elapsed = clock.elapsed();

    for (hit, index) in &merged {
        let detail = if index.is_folder(hit.entry_id) {
            "folder".to_string()
        } else {
            human_size(index.size(hit.entry_id))
        };
        println!(
            "{:>10}  {}  {}",
            detail,
            day(volume::local_time(index.date(hit.entry_id))),
            index.path(hit.entry_id)
        );
    }
    println!(
        "{} in {:.2} ms, searching {}",
        pluralize(total, "result"),
        elapsed.as_secs_f64() * 1000.0,
        indexes
            .iter()
            .map(|i| i.label())
            .collect::<Vec<_>>()
            .join(" ")
    );
    let lost: usize = histories.iter().map(|h| h.search(text, 0).0).sum();
    if lost > 0 {
        println!(
            "Also {} matching that text. To see them: :deleted {text}",
            pluralize(lost, "deletion")
        );
    }
}

fn deletions(histories: &[&History], text: &str) {
    let mut total = 0;
    let mut merged = Vec::new();
    for history in histories {
        let (matched, found) = history.search(text, LIMIT);
        total += matched;
        merged.extend(found);
    }
    merged.sort_by_key(|b| std::cmp::Reverse(b.date));
    merged.truncate(LIMIT);
    for deletion in merged {
        let detail = match deletion.size {
            Some(size) => human_size(size),
            None if deletion.folder => "folder".to_string(),
            None => "?".to_string(),
        };
        println!(
            "{}  {:>10}  {:<10}  {}{}",
            moment(deletion.seconds()),
            detail,
            if deletion.recycled {
                "recycled"
            } else {
                "permanent"
            },
            deletion.path,
            if deletion.folder { "\\" } else { "" }
        );
    }
    println!("{}", pluralize(total, "deletion"));
}

fn largest(indexes: &[&Index]) {
    let mut merged: Vec<_> = indexes
        .iter()
        .flat_map(|i| i.largest_files(LIMIT).into_iter().map(move |g| (g, i)))
        .collect();
    merged.sort_by_key(|((_, size), _)| std::cmp::Reverse(*size));
    for ((entry_id, size), index) in merged.into_iter().take(LIMIT) {
        println!("{:>10}  {}", human_size(size), index.path(entry_id));
    }
}

fn space(indexes: &[&Index], path: &str) {
    let chosen: Vec<&&Index> = match path.split_once(':') {
        Some((letter, _)) => indexes
            .iter()
            .filter(|i| i.label().eq_ignore_ascii_case(&format!("{letter}:")))
            .collect(),
        None => indexes.iter().collect(),
    };
    let mut found = false;
    for index in chosen {
        let Some(folder) = index.locate(path).filter(|&c| index.is_folder(c)) else {
            continue;
        };
        found = true;
        println!(
            "{:>10}  {}",
            human_size(index.allocated_size(folder)),
            index.path(folder)
        );
        for (entry_id, size) in index.children_by_size(folder, LIMIT) {
            let mark = if index.is_folder(entry_id) { "\\" } else { "" };
            println!("{:>10}    {}{mark}", human_size(size), index.name(entry_id));
        }
    }
    if !found {
        println!("Folder not found");
    }
}

fn pluralize(count: usize, name: &str) -> String {
    format!("{count} {name}{}", if count == 1 { "" } else { "s" })
}

fn human_size(bytes: u64) -> String {
    let mut value = bytes as f64;
    for unit in ["B", "KB", "MB", "GB"] {
        if value < 1024.0 {
            return if unit == "B" {
                format!("{bytes} B")
            } else {
                format!("{value:.1} {unit}")
            };
        }
        value /= 1024.0;
    }
    format!("{value:.1} TB")
}

fn moment(seconds: i64) -> String {
    let local = volume::local_time(seconds);
    let minutes = local.rem_euclid(86_400) / 60;
    format!("{} {:02}:{:02}", day(local), minutes / 60, minutes % 60)
}

fn day(seconds: i64) -> String {
    let z = seconds.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}
