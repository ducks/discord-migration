use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use discord_migration::{disk_archive::DiskArchive, disk_plan::DiskPlan};
use std::{io::Read, path::PathBuf};
#[derive(Parser)]
#[command(version, about = "Archive and review Discord migrations")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    ValidateBundle {
        #[arg(long)]
        bundle: PathBuf,
    },
    Delta {
        #[arg(long)]
        before: PathBuf,
        #[arg(long)]
        after: PathBuf,
        #[arg(long)]
        plan: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
    Bundle {
        #[arg(long)]
        archive: PathBuf,
        #[arg(long)]
        plan: PathBuf,
        #[arg(long)]
        objects: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
    Review {
        #[arg(long)]
        archive: PathBuf,
        #[arg(long)]
        plan: PathBuf,
        #[arg(long)]
        journal: PathBuf,
        #[arg(long, default_value_t = 8766)]
        port: u16,
    },
    Group {
        #[arg(long)]
        archive: PathBuf,
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        planning: Option<PathBuf>,
        #[arg(long)]
        records: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        report: PathBuf,
        #[arg(long)]
        live: bool,
        #[arg(long)]
        allow_model_content: bool,
        /// Defaults to the archive's message count: at most one decision per message.
        #[arg(long)]
        max_calls: Option<usize>,
        #[arg(long, default_value_t = 0.5)]
        max_cost: f64,
    },
    Evaluate {
        #[arg(long)]
        corpus: PathBuf,
        #[arg(long)]
        predictions: Option<PathBuf>,
        /// Score a `group` report for one case: CASE_ID=REPORT (repeatable).
        #[arg(
            long = "run",
            value_name = "CASE_ID=REPORT",
            conflicts_with = "predictions"
        )]
        runs: Vec<String>,
        /// Method label recorded with `--run` scores.
        #[arg(long, requires = "runs")]
        method: Option<String>,
        #[arg(long, default_value = "heldout")]
        split: String,
        #[arg(long)]
        output: PathBuf,
    },
    Plan {
        #[arg(long, value_enum)]
        destination: Option<discord_migration::plan::Destination>,
        #[arg(long)]
        archive: PathBuf,
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        output: PathBuf,
    },
    Download {
        #[arg(long)]
        archive: PathBuf,
        #[arg(long)]
        mock_api: Option<String>,
        #[arg(long, default_value_t = 104857600)]
        max_file_bytes: u64,
        #[arg(long, default_value_t = 10737418240)]
        max_total_bytes: u64,
    },
    Doctor {
        #[arg(long)]
        mock_api: Option<String>,
    },
    Export {
        #[arg(long)]
        metadata_only: bool,
        #[arg(long, default_value_t = 104857600)]
        max_file_bytes: u64,
        #[arg(long, default_value_t = 10737418240)]
        max_total_bytes: u64,
        #[arg(long)]
        scope: PathBuf,
        #[arg(long)]
        archive: PathBuf,
        #[arg(long)]
        mock_api: Option<String>,
    },
    Inspect {
        #[arg(long)]
        archive: PathBuf,
    },
    Validate {
        #[arg(long)]
        archive: PathBuf,
        #[arg(long)]
        objects: Option<PathBuf>,
        #[arg(long)]
        plan: Option<PathBuf>,
    },
}
fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e:#}");
        std::process::exit(1)
    }
}
fn run() -> Result<()> {
    match Cli::parse().command {
        Command::ValidateBundle { bundle } => {
            discord_migration::disk_bundle::validate(&bundle)?;
            println!("valid");
        }
        Command::Delta {
            before,
            after,
            plan,
            output,
        } => {
            let before_root = before.parent().unwrap_or_else(|| std::path::Path::new("."));
            let after_root = after.parent().unwrap_or_else(|| std::path::Path::new("."));
            let baseline = DiskPlan::read_jsonl(DiskArchive::open(&before)?, &plan)?;
            let after_archive = DiskArchive::open(&after)?;
            let report = discord_migration::disk_delta::compare_objects(
                &baseline,
                &after_archive,
                before_root,
                after_root,
                &output,
            )?;
            println!("{}", report);
        }
        Command::Bundle {
            archive,
            plan,
            objects,
            output,
        } => {
            let a = DiskArchive::open(&archive)?;
            let mut p = DiskPlan::read_jsonl(a, &plan)?;
            discord_migration::disk_bundle::build(&mut p, &objects, &output)?;
            println!("{}", output.display());
        }
        Command::Review {
            archive,
            plan,
            journal,
            port,
        } => {
            let a = DiskArchive::open(&archive)?;
            let p = DiskPlan::read_jsonl(a, &plan)?;
            let r = discord_migration::disk_review::DiskReview::open(p, &journal)?;
            discord_migration::workbench::serve(r, port)?;
        }
        Command::Group {
            archive,
            config,
            planning,
            records,
            output,
            report,
            live,
            allow_model_content,
            max_calls,
            max_cost,
        } => {
            anyhow::ensure!(
                !output.exists() && !report.exists() && output != report,
                "output/report must be distinct new files"
            );
            anyhow::ensure!(
                !live || allow_model_content,
                "live grouping requires --allow-model-content for this source"
            );
            let a = DiskArchive::open(&archive)?;
            let max_calls = match max_calls {
                Some(calls) => calls,
                None => usize::try_from(a.store.count("message")?)?.max(1),
            };
            let config: discord_migration::grouping::Config = read_config(&config)?;
            let planning = match planning {
                Some(path) => read_config(&path)?,
                None => Default::default(),
            };
            let mut ledger = discord_migration::decision::Ledger::for_provider(
                &records,
                config.protocol,
                live,
                max_calls,
                max_cost,
                // Replay never calls the provider, so it needs no endpoint.
                if live {
                    config.resolved_endpoint()?
                } else {
                    None
                }
                .as_deref(),
                config.api_key_env.as_deref(),
                config.unpriced,
            )?;
            if let Some(rate) = config.requests_per_second {
                ledger.pace(rate)?;
            }
            let (mut plan, mut run) =
                discord_migration::disk_grouping::group(a, &planning, &config, &mut ledger)?;
            run.cost = ledger.reported_cost();
            let mut merged = None;
            if let Some(merge) = &config.merge {
                // Its own records directory, keyed by each topic's first message, and at
                // most one decision per topic.
                let topics = usize::try_from(plan.topic_count()?)?.max(1);
                let mut merges = discord_migration::decision::Ledger::for_provider(
                    &records.join("merge"),
                    config.protocol,
                    live,
                    topics,
                    max_cost,
                    if live {
                        config.resolved_endpoint()?
                    } else {
                        None
                    }
                    .as_deref(),
                    config.api_key_env.as_deref(),
                    config.unpriced,
                )?;
                if let Some(rate) = config.requests_per_second {
                    merges.pace(rate)?;
                }
                merged = Some(discord_migration::disk_merge::merge(
                    &mut plan,
                    &config,
                    merge,
                    &mut merges,
                )?);
                run.cost = match (run.cost, merges.reported_cost()) {
                    (Some(a), Some(b)) => Some(a + b),
                    _ => None,
                };
            }
            run.write_new(&plan, &report)?;
            plan.write_new(&output)?;
            println!(
                "{}",
                serde_json::json!({"topics":plan.topic_count()?,"unresolved":plan.store().count("plan_issue")?,"calls_including_replay":ledger.calls,"merge":merged,"recorded_cost":run.cost})
            );
        }
        Command::Evaluate {
            corpus,
            predictions,
            runs,
            method,
            split,
            output,
        } => {
            let report = if runs.is_empty() {
                discord_migration::evaluation::evaluate(&corpus, predictions.as_deref(), &split)?
            } else {
                let runs = runs
                    .iter()
                    .map(|spec| {
                        let (case, path) = spec
                            .split_once('=')
                            .context("--run expects CASE_ID=REPORT")?;
                        Ok((case.to_owned(), PathBuf::from(path)))
                    })
                    .collect::<Result<Vec<_>>>()?;
                discord_migration::evaluation::evaluate_runs(
                    &corpus,
                    &runs,
                    method.as_deref().unwrap_or("group report"),
                    &split,
                )?
            };
            discord_migration::evaluation::write_report(&report, &output)?;
            println!("{}", report["aggregate"]);
        }
        Command::Plan {
            destination,
            archive,
            config,
            output,
        } => {
            let a = DiskArchive::open(&archive)?;
            let mut config = match config {
                Some(path) => {
                    use std::io::Read;
                    let mut bytes = Vec::new();
                    std::fs::File::open(path)?
                        .take(1024 * 1024 + 1)
                        .read_to_end(&mut bytes)?;
                    anyhow::ensure!(
                        bytes.len() <= 1024 * 1024,
                        "planning config exceeds 1 MiB; apply mappings through paginated review"
                    );
                    toml::from_str(std::str::from_utf8(&bytes)?)?
                }
                None => discord_migration::planner::Config::default(),
            };
            if let Some(destination) = destination {
                config.destination = destination;
            }
            let plan = DiskPlan::build(a, &config)?;
            plan.write_new(&output)?;
            println!(
                "{}",
                serde_json::json!({"topics":plan.topic_count()?,"unresolved":plan.store().count("plan_issue")?,"sha256":plan.digest()?})
            );
        }
        Command::Download {
            archive,
            mock_api,
            max_file_bytes,
            max_total_bytes,
        } => {
            let downloader = discord_migration::media::Downloader::new(
                max_file_bytes,
                max_total_bytes,
                mock_api.as_deref(),
            )?;
            let result =
                discord_migration::media::download(&api(mock_api)?, &archive, &downloader)?;
            println!(
                "{}",
                serde_json::json!({"attachments":result.attachments,"downloaded":result.downloaded})
            );
        }
        Command::Doctor { mock_api } => println!("{}", api(mock_api)?.doctor()?),
        Command::Export {
            scope,
            archive,
            mock_api,
            metadata_only,
            max_file_bytes,
            max_total_bytes,
        } => {
            let mut bytes = Vec::new();
            std::fs::File::open(scope)?
                .take((discord_migration::disk_archive::MAX_RECORD_BYTES + 1) as u64)
                .read_to_end(&mut bytes)?;
            anyhow::ensure!(
                bytes.len() <= discord_migration::disk_archive::MAX_RECORD_BYTES,
                "scope configuration exceeds 1 MiB"
            );
            let scope: discord_migration::export::Scope =
                toml::from_str(std::str::from_utf8(&bytes)?)?;
            let downloader = discord_migration::media::Downloader::new(
                max_file_bytes,
                max_total_bytes,
                mock_api.as_deref(),
            )?;
            let result = discord_migration::export::run(
                &api(mock_api)?,
                &scope,
                &archive,
                if metadata_only {
                    None
                } else {
                    Some(&downloader)
                },
            )?;
            println!(
                "{}",
                serde_json::json!({"messages":result.messages,"completed":result.completed,"archive":archive.join("archive.json")})
            );
        }
        Command::Inspect { archive } => {
            DiskArchive::open(&archive)?.inspect(std::io::stdout().lock())?;
            println!();
        }
        Command::Validate {
            archive,
            objects,
            plan,
        } => {
            let a = DiskArchive::open(&archive)?;
            if let Some(root) = objects {
                a.validate(Some(&root))?;
            }
            if let Some(path) = plan {
                DiskPlan::read_jsonl(a, &path)?;
            }
            println!("valid");
        }
    }
    Ok(())
}

fn api(mock: Option<String>) -> Result<discord_migration::discord::Discord> {
    match mock {
        Some(url) => discord_migration::discord::Discord::mock(&url),
        None => discord_migration::discord::Discord::live(
            std::env::var("DISCORD_BOT_TOKEN")
                .map_err(|_| anyhow::anyhow!("DISCORD_BOT_TOKEN is required for live export"))?,
        ),
    }
}

fn read_config<T: serde::de::DeserializeOwned>(path: &std::path::Path) -> Result<T> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take((discord_migration::disk_archive::MAX_RECORD_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() <= discord_migration::disk_archive::MAX_RECORD_BYTES,
        "configuration exceeds 1 MiB"
    );
    Ok(toml::from_str(std::str::from_utf8(&bytes)?)?)
}
