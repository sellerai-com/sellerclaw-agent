//! Commands of the computer itself (`podman`, `wsl.exe`, `limactl`). Behind a trait, so an engine is
//! tested by the commands it gives and by how it reads the answers.

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncWrite};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
    pub stdin: Vec<u8>,
    pub timeout: Duration,
}

impl Cmd {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            env: Vec::new(),
            stdin: Vec::new(),
            timeout: Duration::from_secs(60),
        }
    }

    pub fn args<I: IntoIterator<Item = S>, S: Into<OsString>>(mut self, args: I) -> Self {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    pub fn env(mut self, name: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.env.push((name.into(), value.into()));
        self
    }

    pub fn stdin(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.stdin = bytes.into();
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// One line for logs and tests.
    pub fn line(&self) -> String {
        let mut line = self.program.display().to_string();
        for arg in &self.args {
            line.push(' ');
            line.push_str(&arg.to_string_lossy());
        }
        line
    }

    fn build(&self) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(&self.program);
        command.args(&self.args).envs(self.env.iter().map(|(k, v)| (k, v)));
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        command
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    /// `None`: ended by a signal.
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Output {
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }

    pub fn out(&self) -> String {
        String::from_utf8_lossy(&self.stdout).trim().to_owned()
    }

    pub fn err(&self) -> String {
        String::from_utf8_lossy(&self.stderr).trim().to_owned()
    }
}

pub trait Io: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Io for T {}

/// A two-way byte stream.
pub type Stream = Box<dyn Io>;

/// A command that keeps running until this is dropped.
#[async_trait]
pub trait Running: Send + Sync {
    fn alive(&mut self) -> bool;
    async fn kill(&mut self);
}

#[async_trait]
pub trait Host: Send + Sync {
    /// Runs to the end. `Err` only when the program could not be started or ran out of time.
    async fn run(&self, cmd: Cmd) -> io::Result<Output>;
    /// Starts it and lets it run; its output goes to the program's log.
    async fn hold(&self, cmd: Cmd) -> io::Result<Box<dyn Running>>;
    /// Its standard input and output as one stream.
    async fn pipe(&self, cmd: Cmd) -> io::Result<Stream>;
}

pub struct RealHost;

struct Child(tokio::process::Child);

#[async_trait]
impl Running for Child {
    fn alive(&mut self) -> bool {
        matches!(self.0.try_wait(), Ok(None))
    }

    async fn kill(&mut self) {
        let _ = self.0.kill().await;
    }
}

/// Keeps the child for as long as its pipe is in use.
struct Pipe {
    io: tokio::io::Join<tokio::process::ChildStdout, tokio::process::ChildStdin>,
    _child: tokio::process::Child,
}

impl AsyncRead for Pipe {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl AsyncWrite for Pipe {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        std::pin::Pin::new(&mut self.io).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

#[async_trait]
impl Host for RealHost {
    async fn run(&self, cmd: Cmd) -> io::Result<Output> {
        use tokio::io::AsyncWriteExt;

        tracing::debug!(command = %cmd.line(), "run");
        let mut child = cmd
            .build()
            .stdin(if cmd.stdin.is_empty() { Stdio::null() } else { Stdio::piped() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let stdin = child.stdin.take();
        let work = async {
            let feed = async {
                if let Some(mut stdin) = stdin {
                    // A command that does not read all of it is not a failure by itself.
                    let _ = stdin.write_all(&cmd.stdin).await;
                }
            };
            let ((), output) = tokio::join!(feed, child.wait_with_output());
            output
        };
        let output = tokio::time::timeout(cmd.timeout, work).await.map_err(|_| {
            io::Error::new(io::ErrorKind::TimedOut, format!("{} took too long", cmd.line()))
        })??;
        tracing::debug!(command = %cmd.line(), code = output.status.code(), "done");
        Ok(Output { code: output.status.code(), stdout: output.stdout, stderr: output.stderr })
    }

    async fn hold(&self, cmd: Cmd) -> io::Result<Box<dyn Running>> {
        use tokio::io::{AsyncBufReadExt, BufReader};

        tracing::debug!(command = %cmd.line(), "hold");
        let mut child = cmd
            .build()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        if let Some(stderr) = child.stderr.take() {
            let name = cmd.program.display().to_string();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::info!(from = %name, "{line}");
                }
            });
        }
        Ok(Box::new(Child(child)))
    }

    async fn pipe(&self, cmd: Cmd) -> io::Result<Stream> {
        tracing::debug!(command = %cmd.line(), "pipe");
        let mut child = cmd
            .build()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let (Some(stdout), Some(stdin)) = (child.stdout.take(), child.stdin.take()) else {
            return Err(io::Error::other("no pipes"));
        };
        Ok(Box::new(Pipe { io: tokio::io::join(stdout, stdin), _child: child }))
    }
}
