mod agent;
mod args;
mod awake;
mod batch;
mod changes;
mod checkout;
mod envcache;
mod failure;
mod load;
mod mine;
mod power;
mod report;
mod results;
mod retrieval;
mod run;
mod runs;
mod shell;
mod study;
mod summary;
mod trace;
mod trial;

use std::process::ExitCode;

use anyhow::Result;

fn main() -> Result<ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args::parse(&args)? {
        args::Command::Help => {
            println!("{}", args::USAGE);
            Ok(ExitCode::SUCCESS)
        }
        args::Command::Run(args) => run::run(&args),
        args::Command::Compare(args) => run::compare(&args),
        args::Command::Report(path) => report::show(&path),
        args::Command::Study(path) => run::compare(&study::load(&path)?),
        args::Command::Mine(args) => mine::command::run(&args),
        args::Command::Summary(folder) => summary::show(&folder),
        args::Command::Power(args) => power::run(&args),
        args::Command::Trace(path) => trace::show(&path),
        args::Command::Retrieval { task, runs } => retrieval::show(&task, &runs),
        args::Command::Why { task, runs } => failure::show(&task, &runs),
    }
}
