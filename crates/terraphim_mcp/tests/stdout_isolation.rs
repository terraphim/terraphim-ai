//! The stdout-isolation pattern documented on `McpServer::serve_io`, over a
//! real child process and its real pipes.
//!
//! The test binary re-executes itself as the child (selected by an
//! environment variable). The child duplicates its stdout, points descriptor
//! 1 at stderr, and serves through the duplicate, while it writes junk to its
//! own stdout before serving and from inside a tool call. The parent speaks
//! JSON-RPC to it over its stdin and stdout and checks that every byte it
//! reads is JSON-RPC, and that the junk arrived on stderr instead.
//!
//! This target has no libtest harness (`harness = false`): libtest prints to
//! stdout before a test runs, which would reach the pipe before the child
//! could isolate it.

#[cfg(unix)]
mod io_session;

#[cfg(unix)]
mod unix {
    use std::os::fd::AsFd;
    use std::process::Stdio;

    use serde_json::{Value, json};
    use terraphim_mcp::server::{McpServer, ServerIdentity};
    use terraphim_tools::{
        Content, Tool, ToolAnnotations, ToolContext, ToolOutput, ToolRegistry, ToolResult, ToolSpec,
    };
    use tokio::io::{AsyncReadExt, BufReader};

    use super::io_session::Session;

    /// Set in the child's environment.
    pub const CHILD_ENV: &str = "TERRAPHIM_MCP_STDOUT_ISOLATION_CHILD";
    const CAPABILITY: &str = "terraphim.test.shout";
    const JUNK_BEFORE_SERVING: &str = "JUNK printed before serving";
    const JUNK_WITHOUT_NEWLINE: &str = "JUNK written without a newline";
    const JUNK_FROM_TOOL: &str = "JUNK printed by a tool";

    /// Prints junk to stdout, as code shared with a CLI might, then answers.
    struct Shout(ToolSpec);

    #[async_trait::async_trait]
    impl Tool for Shout {
        fn spec(&self) -> &ToolSpec {
            &self.0
        }

        async fn call(&self, _args: Value, _ctx: &ToolContext) -> ToolResult {
            println!("{JUNK_FROM_TOOL}");
            Ok(ToolOutput::success(vec![Content::text("shouted")]))
        }
    }

    /// The child: isolate stdout, print junk, serve one session.
    pub fn child() -> Result<(), Box<dyn std::error::Error>> {
        use std::io::Write;

        // The pattern under test, as `serve_io` documents it.
        let protocol_out = std::io::stdout().as_fd().try_clone_to_owned()?;
        rustix::stdio::dup2_stdout(std::io::stderr())?;

        println!("{JUNK_BEFORE_SERVING}");
        let mut stdout = std::io::stdout();
        stdout.write_all(JUNK_WITHOUT_NEWLINE.as_bytes())?;
        stdout.flush()?;

        let mut registry = ToolRegistry::new();
        registry.register(Shout(ToolSpec::new(
            "shout",
            "Shout",
            "Print to stdout and answer.",
            json!({"type": "object"}),
            ToolAnnotations::READ_ONLY_CLOSED,
            CAPABILITY,
        )))?;
        let server = McpServer::builder(registry, ToolContext::new().with_grants([CAPABILITY]))
            .identity(ServerIdentity::new("stdout-isolation-child", "0"))
            .build();

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        runtime.block_on(async {
            let writer = tokio::fs::File::from_std(std::fs::File::from(protocol_out));
            server.serve_io(tokio::io::stdin(), writer).await
        })?;
        Ok(())
    }

    /// The parent: drive the child and inspect both of its output streams.
    pub async fn parent() {
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
            .env(CHILD_ENV, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn the child");

        // Drain stderr concurrently so a full pipe can never stall the child.
        let mut stderr = child.stderr.take().unwrap();
        let stderr_reader = tokio::spawn(async move {
            let mut text = String::new();
            stderr.read_to_string(&mut text).await.unwrap();
            text
        });

        let mut session = Session::new(
            BufReader::new(child.stdout.take().unwrap()),
            child.stdin.take().unwrap(),
        );

        let initialize = session.initialize().await;
        assert_eq!(
            initialize["result"]["serverInfo"]["name"], "stdout-isolation-child",
            "{initialize}"
        );

        let list = session.request("tools/list", json!({})).await;
        assert_eq!(list["result"]["tools"][0]["name"], "shout", "{list}");
        assert_eq!(
            list["result"]["tools"].as_array().map(Vec::len),
            Some(1),
            "{list}"
        );

        let call = session
            .request("tools/call", json!({"name": "shout", "arguments": {}}))
            .await;
        assert_eq!(call["result"]["isError"], false, "{call}");
        assert_eq!(call["result"]["content"][0]["text"], "shouted", "{call}");

        // Hang up; the child's session ends and the child exits cleanly.
        let received = session.finish().await;
        let status = tokio::time::timeout(std::time::Duration::from_secs(30), child.wait())
            .await
            .expect("the child exits once the client hangs up")
            .unwrap();
        let stderr = stderr_reader.await.unwrap();
        assert!(
            status.success(),
            "child failed: {status}; stderr:\n{stderr}"
        );

        // Everything on the protocol pipe is JSON-RPC 2.0, one message a line.
        assert!(received.len() >= 3, "{received:?}");
        for line in &received {
            assert!(line.ends_with('\n'), "partial line {line:?}");
            let message: Value = serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("non-JSON on the protocol pipe {line:?}: {e}"));
            assert_eq!(message["jsonrpc"], "2.0", "{line}");
            assert!(!line.contains("JUNK"), "junk on the protocol pipe: {line}");
        }

        // The junk was really written, to stderr.
        for junk in [JUNK_BEFORE_SERVING, JUNK_WITHOUT_NEWLINE, JUNK_FROM_TOOL] {
            assert!(
                stderr.contains(junk),
                "{junk:?} missing from stderr:\n{stderr}"
            );
        }
    }
}

#[cfg(unix)]
fn main() {
    if std::env::var_os(unix::CHILD_ENV).is_some() {
        let code = match unix::child() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("stdout-isolation child failed: {e}");
                1
            }
        };
        // Exit at once: the session is over, and tokio's stdin reader thread
        // must not hold the process open.
        std::process::exit(code);
    }

    // Honour the libtest arguments that matter without a harness: `--list`,
    // `--ignored` (this test is not ignored) and a name filter.
    const NAME: &str = "junk_on_stdout_never_reaches_the_protocol_pipe";
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--list") {
        println!("{NAME}: test");
        return;
    }
    let filtered_out = args.iter().any(|arg| arg == "--ignored")
        || args
            .iter()
            .filter(|arg| !arg.starts_with('-'))
            .any(|filter| !NAME.contains(filter.as_str()));
    if filtered_out {
        println!("running 0 tests");
        return;
    }

    println!("running 1 test");
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(unix::parent());
    println!("test {NAME} ... ok");
}

#[cfg(not(unix))]
fn main() {
    println!("stdout_isolation: descriptor duplication is tested on unix only");
}
