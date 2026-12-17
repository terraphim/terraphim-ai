"""Build just the native canary from staged source; no downloads or installs."""

import os
import subprocess
from kg_base import HOME, HERE, LIMIT, admit, command, parse_usage, status_lock


def build():
    # Generate reduced manifests only in the launcher's private scratch tree.
    # This deliberately excludes Stripe, Redis, LLM and learning integrations.
    (HERE / "Cargo.toml").write_text("""[workspace]
resolver="2"
members=["crates/*", "fcctl-*"]
[workspace.package]
edition="2024"
rust-version="1.91"
[workspace.dependencies]
tokio={version="1",features=["full"]}
serde={version="1",features=["derive"]}
serde_json="1"
uuid={version="1",features=["serde","v4"]}
chrono={version="0.4",features=["serde"]}
async-trait="0.1"
thiserror="2"
anyhow="1"
log="0.4"
tempfile="3"
[profile.dev]
debug=0
incremental=false
""")
    shared = HERE / "crates/terraphim_github_runner"
    manifest = shared / "Cargo.toml"
    manifest.write_text(
        manifest.read_text().split("[features]")[0]
        + """[features]
github-runner=[]
[dependencies]
"""
        + manifest.read_text()
        .split("[dependencies]")[1]
        .split("# Internal dependencies")[0]
        + """[dev-dependencies]
env_logger="0.11"
tokio={workspace=true,features=["test-util"]}
"""
    )
    lib = shared / "src/lib.rs"
    src = lib.read_text().replace("pub mod learning;", "")
    lib.write_text(
        src.split("pub use learning::{")[0]
        + "pub use models::{"
        + src.split("pub use models::{")[1]
        .split("pub use learning::Evolution")[0]
        .rstrip()
        .removesuffix('#[cfg(feature = "github-runner")]')
    )
    for name, body, deps in [
        ("core", "pub mod snapshot { pub mod disk; }", ""),
        (
            "repl",
            "mod serial_frame; mod serial_executor {pub(crate) use crate::serial_frame;} pub mod headless; pub mod kg_api;",
            "",
        ),
        (
            "web",
            None,
            """fcctl-core={path="../fcctl-core"}
fcctl-repl={path="../fcctl-repl"}
axum="0.7"
serde.workspace=true
serde_json.workspace=true
tokio.workspace=true
uuid.workspace=true
subtle="2.6"
[[bin]]
name="fcctl-kg"
path="src/kg_server.rs"
""",
        ),
    ]:
        crate = HERE / f"fcctl-{name}"
        if body:
            (crate / "src/lib.rs").write_text(body)
        (crate / "Cargo.toml").write_text(
            f'[package]\nname="fcctl-{name}"\nversion="0.1.0"\nedition="2021"\n[dependencies]\n'
            + deps
        )
    env = dict(
        os.environ,
        CARGO_TARGET_DIR=str(HERE / "target"),
        CARGO_BUILD_JOBS="4",
        RUSTC=subprocess.check_output(["rustup", "which", "rustc"], text=True).strip(),
    )
    cargo = subprocess.check_output(["rustup", "which", "cargo"], text=True).strip()
    with status_lock(HOME / ".terraphim-checkpoint-probe.json"):

        def usage():
            return parse_usage(command("btrfs", "filesystem", "usage", "-b", "/home"))

        baseline = usage()
        for args in [
            ("build", "--bins", "--examples"),
            ("test", "-p", "terraphim_gitea_runner", "--lib", "--", "kg"),
            ("test", "-p", "terraphim_github_runner", "--lib", "--", "workflow::"),
            (
                "test",
                "-p",
                "fcctl-core",
                "-p",
                "fcctl-repl",
                "-p",
                "fcctl-web",
                "--lib",
                "--bins",
            ),
        ]:
            admit(usage(), LIMIT, baseline)
            subprocess.run(
                [cargo, args[0], "--offline", "-q", *args[1:]],
                cwd=HERE,
                env=env,
                check=True,
                timeout=420,
            )
        admit(usage(), LIMIT, baseline)


if __name__ == "__main__":
    if (
        HERE.parent != HOME
        or not HERE.name.startswith(".kg-native.")
        or (HERE / "Cargo.toml").exists()
    ):
        raise RuntimeError("expected new private staging directory")
    build()
