use std::path::PathBuf;

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn run() -> terraphim_rlm::error::RlmResult<()> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--config")) {
        return Err(terraphim_rlm::RlmError::ManagedProtocol {
            message: "expected --config".into(),
        });
    }
    let config =
        PathBuf::from(
            args.next()
                .ok_or_else(|| terraphim_rlm::RlmError::ManagedProtocol {
                    message: "missing config path".into(),
                })?,
        );
    let operation = args
        .next()
        .and_then(|v| v.into_string().ok())
        .ok_or_else(|| terraphim_rlm::RlmError::ManagedProtocol {
            message: "missing operation".into(),
        })?;
    if operation == "supervise" {
        let run_id = args
            .next()
            .and_then(|v| v.into_string().ok())
            .ok_or_else(|| terraphim_rlm::RlmError::ManagedProtocol {
                message: "missing run id".into(),
            })?;
        if args.next().is_some() {
            return Err(terraphim_rlm::RlmError::ManagedProtocol {
                message: "unexpected arguments".into(),
            });
        }
        terraphim_rlm::managed_job::endpoint::supervise(&config, &run_id)
    } else {
        if args.next().is_some() {
            return Err(terraphim_rlm::RlmError::ManagedProtocol {
                message: "unexpected arguments".into(),
            });
        }
        terraphim_rlm::managed_job::endpoint::dispatch(&config, &operation)
    }
}
