use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread::sleep;
use std::time::{Duration, Instant};

#[cfg(windows)]
#[path = "windows.rs"]
mod system;
#[cfg(not(windows))]
#[path = "other.rs"]
mod system;

const VARIANTS: [(&str, &str, &[&str]); 3] = [
    ("Native, no GPU", "lab-native", &["--test"]),
    ("Native, GPU", "lab-native", &["--test", "--gpu"]),
    ("Tauri", "lab-tauri", &["--test"]),
];
const IDLE: [(&str, &[&str]); 4] = [
    ("Just opened", &["--trace"]),
    ("Just opened, without program icons", &["--trace", "--no-icons"]),
    ("After the test", &["--trace", "--test"]),
    ("Just opened, without counting", &[]),
];
const STARTS: usize = 3;
const LIMIT: Duration = Duration::from_secs(90);

#[derive(Default)]
struct Measures {
    size: f64,
    start: Vec<f64>,
    lines: HashMap<String, Vec<f64>>,
    memory: f64,
    idle: f64,
    cpu: f64,
    moving: f64,
    processes: usize,
}

fn run(program: &Path, arguments: &[&str], full: bool, result: &mut Measures) -> Result<(), String> {
    let began = Instant::now();
    let mut child = Command::new(program)
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    let output = child.stdout.take().unwrap();
    let (send, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if send.send((Instant::now(), line)).is_err() {
                break;
            }
        }
    });
    let mut mark = None;
    let outcome = loop {
        let left = LIMIT.saturating_sub(began.elapsed());
        let Ok((time, line)) = lines.recv_timeout(left) else {
            break Err("the window closed or did not answer in time".to_string());
        };
        let mut words = line.split_whitespace();
        match words.next() {
            Some("ready") => {
                result.start.push(time.duration_since(began).as_secs_f64() * 1000.0);
                if !full {
                    break Ok(());
                }
                mark = Some((Instant::now(), system::usage(child.id()).1));
            }
            Some("settled") => {
                sleep(Duration::from_secs(5));
                let (memory, busy, processes) = system::usage(child.id());
                sleep(Duration::from_secs(10));
                let (idle, later, _) = system::usage(child.id());
                result.memory = memory;
                result.idle = idle;
                result.cpu = (later - busy) / 10.0 * 100.0;
                result.processes = processes;
                break Ok(());
            }
            Some(label) => {
                if label == "switch" {
                    if let Some((time, busy)) = mark.take() {
                        let used = system::usage(child.id()).1 - busy;
                        result.moving = used / time.elapsed().as_secs_f64() * 100.0;
                    }
                }
                let values = words.filter_map(|word| word.parse().ok()).collect();
                result.lines.insert(label.to_string(), values);
            }
            None => {}
        }
    };
    if let Some(mut input) = child.stdin.take() {
        let _ = input.write_all(b"quit\n");
    }
    let closing = Instant::now();
    while closing.elapsed() < Duration::from_secs(3) {
        if matches!(child.try_wait(), Ok(Some(_))) {
            break;
        }
        sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    sleep(Duration::from_secs(1));
    outcome
}

fn watch(folder: &Path, arguments: &[&str]) -> Result<(), String> {
    let program = folder.join(format!("lab-native{}", std::env::consts::EXE_SUFFIX));
    let mut child = Command::new(program)
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    let output = child.stdout.take().unwrap();
    let (send, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    if arguments.contains(&"--test") {
        let began = Instant::now();
        while lines.recv_timeout(LIMIT.saturating_sub(began.elapsed())).map_err(|error| error.to_string())? != "settled" {}
    }
    sleep(Duration::from_secs(5));
    let counts = |line: Option<String>| -> HashMap<String, u64> {
        line.unwrap_or_default()
            .split_whitespace()
            .filter_map(|word| word.split_once(':'))
            .filter_map(|(name, count)| Some((name.to_string(), count.parse().ok()?)))
            .collect()
    };
    let last = || counts(lines.try_iter().filter(|line| line.starts_with("trace")).last());
    let (events, threads) = (last(), system::threads(child.id()));
    let mut busy = system::usage(child.id()).1;
    print!("  CPU every 2 s:");
    for _ in 0..5 {
        sleep(Duration::from_secs(2));
        let now = system::usage(child.id()).1;
        print!(" {:.2} %", (now - busy) / 2.0 * 100.0);
        let _ = std::io::stdout().flush();
        busy = now;
    }
    println!();
    let mut later: Vec<(String, f64)> = system::threads(child.id())
        .into_iter()
        .map(|(name, time)| {
            let before = threads.iter().find(|(other, _)| *other == name).map_or(0.0, |(_, time)| *time);
            (name, (time - before) / 10.0 * 100.0)
        })
        .filter(|(_, share)| *share > 0.0)
        .collect();
    later.sort_by(|a, b| b.1.total_cmp(&a.1));
    for (name, share) in later {
        println!("  thread {name}: {share:.2} %");
    }
    let mut changes: Vec<(String, u64)> = last()
        .into_iter()
        .map(|(name, count)| (name.clone(), count - events.get(&name).copied().unwrap_or(0)))
        .filter(|(_, count)| *count > 0)
        .collect();
    changes.sort_by(|a, b| b.1.cmp(&a.1));
    for (name, count) in changes {
        println!("  {name}: {count}");
    }
    let _ = child.kill();
    let _ = child.wait();
    Ok(())
}

fn family(root: u32, parents: &HashMap<u32, u32>) -> Vec<u32> {
    let mut family = vec![root];
    let mut next = 0;
    while next < family.len() {
        let parent = family[next];
        for (id, above) in parents {
            if *above == parent && !family.contains(id) {
                family.push(*id);
            }
        }
        next += 1;
    }
    family
}

fn main() {
    let folder = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_default();
    if std::env::args().nth(1).as_deref() == Some("idle") {
        println!("Four windows will stay open and still, one after another, for about 20 seconds each.\nLeave the mouse and keyboard alone.\n");
        for (name, arguments) in IDLE {
            println!("{name}");
            if let Err(error) = watch(&folder, arguments) {
                println!("  could not be tested: {error}");
            }
            println!();
        }
        return;
    }
    let wanted = std::env::args().nth(1).unwrap_or_default().to_lowercase();
    println!("Several windows will open one after another. Leave the mouse and keyboard alone.\n");
    let mut results = Vec::new();
    for (name, program, arguments) in VARIANTS {
        if !name.to_lowercase().contains(&wanted) {
            continue;
        }
        println!("Testing {name}...");
        let program = folder.join(format!("{program}{}", std::env::consts::EXE_SUFFIX));
        let mut result = Measures {
            size: std::fs::metadata(&program).map_or(0.0, |data| data.len() as f64 / 1_048_576.0),
            ..Default::default()
        };
        let mut outcome = Ok(());
        for turn in 0..STARTS {
            outcome = run(&program, arguments, turn == STARTS - 1, &mut result);
            if outcome.is_err() {
                break;
            }
        }
        match outcome {
            Ok(()) => results.push((name, result)),
            Err(error) => println!("  {name} could not be tested: {error}"),
        }
    }
    print!("\n{:<34}", "");
    for (name, _) in &results {
        print!("{name:>18}");
    }
    println!();
    let row = |label: &str, value: &dyn Fn(&Measures) -> String| {
        print!("{label:<34}");
        for (_, result) in &results {
            print!("{:>18}", value(result));
        }
        println!();
    };
    let pick = |result: &Measures, label: &str, i: usize| {
        result
            .lines
            .get(label)
            .and_then(|values| values.get(i))
            .map_or("-".to_string(), |value| format!("{value:.1} ms"))
    };
    row("First start", &|r| r.start.first().map_or("-".into(), |v| format!("{v:.0} ms")));
    row("Later starts", &|r| r.start.last().map_or("-".into(), |v| format!("{v:.0} ms")));
    row("Memory after use", &|r| format!("{:.1} MB", r.memory));
    row("Memory 10 s later", &|r| format!("{:.1} MB", r.idle));
    row("CPU while still", &|r| format!("{:.2} %", r.cpu));
    row("CPU while animating", &|r| format!("{:.2} %", r.moving));
    row("Processes", &|r| r.processes.to_string());
    row("Program size", &|r| format!("{:.1} MB", r.size));
    row("Folder change, typical", &|r| pick(r, "open", 0));
    row("Folder change, slowest", &|r| pick(r, "open", 2));
    row("Large folder opens in", &|r| pick(r, "big", 0));
    row("Animation frame, typical", &|r| pick(r, "switch", 0));
    row("Animation frame, slow 5%", &|r| pick(r, "switch", 1));
    row("Scroll frame, typical", &|r| pick(r, "scroll", 0));
    row("Scroll frame, slow 5%", &|r| pick(r, "scroll", 1));
    println!("\nMemory: {}. A CPU of 100 % means one full core.", system::MEMORY_KIND);
}
