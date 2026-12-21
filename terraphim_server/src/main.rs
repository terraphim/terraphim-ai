//! terraphim API (AXUM) server
#![warn(
    clippy::all,
    clippy::pedantic,
    absolute_paths_not_starting_with_crate,
    rustdoc::invalid_html_tags,
    missing_copy_implementations,
    missing_debug_implementations,
    semicolon_in_expressions_from_macros,
    unreachable_pub,
    unused_extern_crates,
    variant_size_differences,
    clippy::missing_const_for_fn
)]
#![deny(anonymous_parameters, macro_use_extern_crate)]
#![deny(missing_docs)]

use anyhow::Context;
use clap::Parser;
use std::net::SocketAddr;
use terraphim_config::ConfigState;
use terraphim_config::{ConfigBuilder, ConfigId};
use terraphim_persistence::Persistable;
use terraphim_server::{Result, axum_server};
use terraphim_settings::DeviceSettings;
use terraphim_update::{check_for_updates, update_binary};

/// Terraphim AI server with role-based deployment support
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// Role configuration to use (Default, `RustEngineer`, `TerraphimEngineer`, Combined)
    #[arg(long, default_value = "TerraphimEngineer")]
    role: String,

    /// Custom config file path (overrides role selection)
    #[arg(long)]
    config: Option<String>,

    /// Check for updates without installing
    #[arg(long)]
    check_update: bool,

    /// Update to latest version if available
    #[arg(long)]
    update: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let args = Args::parse();

    // Handle update operations before starting server
    if args.check_update || args.update {
        return handle_update_commands(&args).await;
    }

    match run_server(args).await {
        Ok(()) => Ok(()),
        Err(e) => {
            log::error!("Error: {e:#?}");
            std::process::exit(1)
        }
    }
}

/// Handle update-related commands
async fn handle_update_commands(args: &Args) -> Result<()> {
    let bin_name = env!("CARGO_PKG_NAME");

    if args.update {
        match update_binary(bin_name).await {
            Ok(status) => {
                println!("{status}");
                Ok(())
            }
            Err(e) => {
                eprintln!("Update failed: {e:#}");
                std::process::exit(1);
            }
        }
    } else {
        match check_for_updates(bin_name).await {
            Ok(status) => {
                println!("{status}");
                Ok(())
            }
            Err(e) => {
                eprintln!("Update check failed: {e:#}");
                std::process::exit(1);
            }
        }
    }
}

#[allow(clippy::too_many_lines)]
async fn run_server(args: Args) -> Result<()> {
    // Set up logger for the server
    terraphim_service::logging::init_logging(terraphim_service::logging::detect_logging_config());

    let server_settings =
        DeviceSettings::load_from_env_and_file(None).context("Failed to load settings")?;
    log::info!(
        "Device settings hostname: {:?}",
        server_settings.server_hostname
    );

    log::info!(
        "Found {} storage profiles: {:?}",
        server_settings.profiles.len(),
        server_settings.profiles.keys().collect::<Vec<_>>()
    );
    // Storage opens lazily from 3.0.0, so probe it here (ADR-3756 revision
    // 2): a file store whose root cannot be created or written, or a profile
    // with a removed scheme (sqlite, redb, dashmap), stops start-up with its
    // reason instead of failing at the first request.
    terraphim_persistence::DeviceStorage::instance()
        .await
        .context("storage settings are not usable")?
        .probe()
        .await
        .context("storage failed its start-up probe")?;

    let server_hostname = server_settings
        .server_hostname
        .parse::<SocketAddr>()
        .unwrap_or_else(|_| {
            let port = portpicker::pick_unused_port().expect("Failed to find unused port");
            SocketAddr::from(([127, 0, 0, 1], port))
        });

    let mut config = {
        // Remember whether an explicit --config was provided so we can skip
        // loading persisted config later.
        let has_custom_config = args.config.is_some();

        // Use custom config file if provided, otherwise determine from role
        let config_path = if let Some(custom_config) = args.config {
            std::path::PathBuf::from(custom_config)
        } else {
            // Determine config file based on role
            let config_filename = match args.role.to_lowercase().as_str() {
                "default" => "default_role_config.json",
                "rustengineer" => "rust_engineer_config.json",
                "terraphimengineer" => "terraphim_engineer_config.json",
                "combined" => "combined_roles_config.json",
                _ => {
                    log::warn!(
                        "Unknown role '{}', using terraphim_engineer_config.json",
                        args.role
                    );
                    "terraphim_engineer_config.json"
                }
            };
            std::path::Path::new("terraphim_server/default").join(config_filename)
        };

        log::info!(
            "Loading configuration from {} (role: {})",
            config_path.display(),
            args.role
        );

        if config_path.exists() {
            log::info!(
                "Loading {} role configuration from {}",
                args.role,
                config_path.display()
            );
            match std::fs::read_to_string(&config_path) {
                Ok(config_content) => {
                    match serde_json::from_str::<terraphim_config::Config>(&config_content) {
                        Ok(mut role_config) => {
                            log::info!("✅ Successfully loaded {} role configuration", args.role);
                            // Only load saved config from disk when no explicit --config is
                            // provided. When the user passes --config, they expect the
                            // specified file to be used exactly as-is.
                            if has_custom_config {
                                log::info!(
                                    "Custom config provided via --config; skipping persisted config load"
                                );
                                role_config
                            } else {
                                match role_config.load().await {
                                    Ok(saved_config) => {
                                        log::info!(
                                            "✅ Successfully loaded saved configuration from disk"
                                        );
                                        saved_config
                                    }
                                    Err(e) => {
                                        log::info!(
                                            "No saved config found, using {} role config: {:?}",
                                            args.role,
                                            e
                                        );
                                        role_config
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            log::warn!("Failed to parse {} role config: {:?}", args.role, e);
                            log::info!("Falling back to default server configuration");
                            match ConfigBuilder::new_with_id(ConfigId::Server)
                                .build_default_server()
                                .build()
                            {
                                Ok(mut local_config) => match local_config.load().await {
                                    Ok(config) => {
                                        log::info!(
                                            "Successfully loaded saved configuration from disk"
                                        );
                                        config
                                    }
                                    Err(e) => {
                                        log::info!(
                                            "Failed to load saved config, using default: {e:?}"
                                        );
                                        ConfigBuilder::new_with_id(ConfigId::Server)
                                            .build_default_server()
                                            .build()
                                            .unwrap()
                                    }
                                },
                                Err(e) => panic!("Failed to build config: {e:?}"),
                            }
                        }
                    }
                }
                Err(e) => {
                    log::warn!("Failed to read {} role config file: {:?}", args.role, e);
                    log::info!("Falling back to default server configuration");
                    match ConfigBuilder::new_with_id(ConfigId::Server)
                        .build_default_server()
                        .build()
                    {
                        Ok(mut local_config) => match local_config.load().await {
                            Ok(config) => {
                                log::info!("Successfully loaded saved configuration from disk");
                                config
                            }
                            Err(e) => {
                                log::info!("Failed to load saved config, using default: {e:?}");
                                ConfigBuilder::new_with_id(ConfigId::Server)
                                    .build_default_server()
                                    .build()
                                    .unwrap()
                            }
                        },
                        Err(e) => panic!("Failed to build config: {e:?}"),
                    }
                }
            }
        } else {
            log::info!(
                "{} role config not found at {}",
                args.role,
                config_path.display()
            );
            log::info!("Using default server configuration");
            match ConfigBuilder::new_with_id(ConfigId::Server)
                .build_default_server()
                .build()
            {
                Ok(mut local_config) => match local_config.load().await {
                    Ok(config) => {
                        log::info!("Successfully loaded saved configuration from disk");
                        config
                    }
                    Err(e) => {
                        log::info!("Failed to load saved config, using default: {e:?}");
                        ConfigBuilder::new_with_id(ConfigId::Server)
                            .build_default_server()
                            .build()
                            .unwrap()
                    }
                },
                Err(e) => panic!("Failed to build config: {e:?}"),
            }
        }
    };

    let config_state = ConfigState::new(&mut config)
        .await
        .context("Failed to load config")?;

    // Log available roles for debugging
    log::info!("Server started with {} roles:", config.roles.len());
    for (role_name, role) in &config.roles {
        log::info!(
            "  - Role: {} (relevance: {:?}, kg: {})",
            role_name,
            role.relevance_function,
            role.kg.is_some()
        );
    }

    // Example of adding a role for testing
    // let role = "system operator2".to_string();
    // let thesaurus = load_thesaurus(&AutomataPath::remote_example()).await?;
    // let rolegraph = RoleGraph::new(role.clone(), thesaurus).await?;
    // config_state
    //     .roles
    //     .insert(role, RoleGraphSync::from(rolegraph));
    // log::info!(
    //     "Config Roles: {:?}",
    //     config_state.roles.keys().collect::<Vec<&String>>()
    // );

    axum_server(server_hostname, config_state).await?;

    Ok(())
}
