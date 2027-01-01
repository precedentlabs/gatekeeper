//! Runs the scenarios with one or two builds in turns and prints the medians of the rounds.

use std::{
    env,
    io::{self, Write as _},
    path::{Path, PathBuf},
    process::Stdio,
};

use anyhow::Context as _;
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
};

use crate::{Scenario, scenarios};

/// Of one scenario: what [`load::run`](crate::load::run) prints, and the time that the threads of
/// the server have worked for each request, its share of the logins included, in microseconds.
const COLUMNS: [&str; 6] = [
    "first byte ms",
    "99% ms",
    "whole ms",
    "99% ms",
    "requests/s",
    "server µs",
];

/// The server that programs reach, and where its model server is.
const LINES: [(&str, &str, bool); 4] = [
    ("h1", "near", false),
    ("h2", "near", true),
    ("h1-far", "far", false),
    ("h2-far", "far", true),
];

type Row = [f64; COLUMNS.len()];

/// A process that says something for each line it gets.
struct Process {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
}

struct Server {
    build: PathBuf,
    process: Process,
    dir: TempDir,
}

pub async fn run(base: Option<&Path>, args: &[&str]) -> anyhow::Result<()> {
    let (rounds, names) = match *args {
        ["--rounds", rounds, ref names @ ..] => (rounds.parse()?, names),
        _ => (3, args),
    };
    if rounds == 0 {
        anyhow::bail!("--rounds must be at least 1");
    }
    let builds: Vec<_> = base
        .map(Path::to_path_buf)
        .into_iter()
        .chain([env::current_exe()?])
        .collect();
    let mut model_server =
        Process::start(Command::new(&builds[builds.len() - 1]).arg("model-server"))?;
    let addresses = model_server.line().await?;
    let addresses: Vec<_> = addresses.split(' ').collect();

    writeln!(io::stdout(), "| Scenario | {} |", COLUMNS.join(" | "))?;
    writeln!(io::stdout(), "|---|{}", "---:|".repeat(COLUMNS.len()))?;
    for ((line, set, is_http2), address) in LINES.into_iter().zip(addresses) {
        let chosen: Vec<_> = scenarios(set)
            .iter()
            .map(|scenario| (format!("{line} {}", scenario.name), scenario))
            .filter(|(title, _)| names.is_empty() || names.iter().any(|name| title.contains(name)))
            .collect();
        if chosen.is_empty() || (is_http2 && !cfg!(feature = "bench")) {
            continue;
        }
        let rounds = if set == "far" { 1 } else { rounds };
        let mut results = vec![vec![Vec::new(); builds.len()]; chosen.len()];
        for round in 0..rounds {
            let mut servers = Vec::with_capacity(builds.len());
            for build in &builds {
                servers.push(Server::start(build, address, is_http2).await?);
            }
            // The builds take turns at being the first.
            let turns: Vec<_> = (0..builds.len())
                .map(|turn| (round + turn) % builds.len())
                .collect();
            let all = chosen.iter().enumerate();
            for ((row, (title, scenario)), &build) in
                all.flat_map(|scenario| turns.iter().map(move |build| (scenario, build)))
            {
                let measured = servers[build].measure(set, scenario).await;
                results[row][build].push(measured.with_context(|| title.clone())?);
            }
            for server in servers {
                server.stop().await?;
            }
        }
        for ((title, _), results) in chosen.iter().zip(&results) {
            print(title, results)?;
        }
    }
    model_server
        .child
        .kill()
        .await
        .context("stopping the model server")
}

/// A row of a Markdown table, with the base in front of the arrow.
fn print(title: &str, results: &[Vec<Row>]) -> io::Result<()> {
    write!(io::stdout(), "| {title} |")?;
    for column in 0..COLUMNS.len() {
        let medians: Vec<_> = results
            .iter()
            .map(|rounds| {
                let mut values: Vec<_> = rounds.iter().map(|row| row[column]).collect();
                values.sort_by(f64::total_cmp);
                values[values.len() / 2]
            })
            .collect();
        match medians[..] {
            [base, this] => {
                let change = (this / base - 1.0) * 100.0;
                write!(io::stdout(), " {base:.2} → {this:.2} ({change:+.0}%) |")?;
            }
            _ => write!(io::stdout(), " {:.2} |", medians[0])?,
        }
    }
    writeln!(io::stdout())
}

impl Process {
    fn start(command: &mut Command) -> anyhow::Result<Self> {
        let command = command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = command
            .kill_on_drop(true)
            .spawn()
            .context("starting a process")?;
        Ok(Self {
            stdin: child.stdin.take().context("it has an input")?,
            lines: BufReader::new(child.stdout.take().context("it has an output")?).lines(),
            child,
        })
    }

    async fn line(&mut self) -> anyhow::Result<String> {
        let line = self.lines.next_line().await?;
        line.context("a process of the bench has ended")
    }
}

impl Server {
    async fn start(build: &Path, model_server: &str, is_http2: bool) -> anyhow::Result<Self> {
        let dir = tempfile::tempdir()?;
        let mut command = Command::new(build);
        command.arg("server").arg(dir.path()).arg(model_server);
        if is_http2 {
            command.env("BENCH_HTTP2", "1");
        }
        let mut process = Process::start(&mut command)?;
        process.line().await?;
        Ok(Self {
            build: build.to_path_buf(),
            process,
            dir,
        })
    }

    async fn measure(&mut self, set: &str, scenario: &Scenario) -> anyhow::Result<Row> {
        let before = self.worked().await?;
        let mut command = Command::new(&self.build);
        command.arg("load").arg(self.dir.path());
        command.args([set, scenario.name]);
        let output = command.stderr(Stdio::inherit()).output().await?;
        anyhow::ensure!(output.status.success(), "the load has failed");
        let output = String::from_utf8(output.stdout)?;
        let worked =
            (self.worked().await? - before) / f64::from(scenario.warm_up() + scenario.requests);
        let values = output.split_whitespace().map(str::parse);
        let mut values = values.collect::<Result<Vec<f64>, _>>()?;
        values.push(worked);
        values
            .try_into()
            .ok()
            .context("the other build measures something else")
    }

    async fn worked(&mut self) -> anyhow::Result<f64> {
        self.process.stdin.write_all(b"\n").await?;
        Ok(self.process.line().await?.parse()?)
    }

    async fn stop(mut self) -> anyhow::Result<()> {
        drop(self.process.stdin);
        self.process.child.wait().await?;
        Ok(())
    }
}
