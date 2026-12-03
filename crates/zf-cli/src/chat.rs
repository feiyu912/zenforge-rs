//! Interactive streaming terminal front end (`zenforge-rs chat`).
//!
//! The session is transport-agnostic: it reads raw input lines from any
//! [`AsyncBufRead`] and writes plain ANSI to any [`Write`], so the binary can
//! hand it stdin/stdout while tests drive it with scripted buffers. Rendering
//! is pure ANSI with no terminal library, keeping the binary free of heavy
//! dependencies.
//!
//! A single reader task owns stdin for the whole session and hands lines to
//! the session loop through a channel, so neither the between-turn prompt nor
//! an in-flight run can race stdout for the same line. While a run is in
//! flight, every [`crate::chat`] event (streamed deltas, tool calls and
//! results, the run's end) renders the moment it is emitted; a `pending`
//! approval is asked inline with `[y/a/n]`, and Ctrl-C (`\u{3}`) or
//! `/cancel` cancels that run through [`Runner::cancel_run`].

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::task::Poll;

use anyhow::Context;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use zf_approval::{ApprovalBroker, ApprovalRequest, Approver, Decision as ApprovalDecision};
use zf_core::{Event, RunId};
use zf_memory::{Entry, FileStore, Scope, Store};
use zf_runtime::Runner;
use zf_store::SqliteStore;
use zf_tools::{Tool, ToolRegistry};

/// ANSI SGR codes for the pieces the session tints.
const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const RESET: &str = "\x1b[0m";
const CYAN: &str = "\x1b[36m";
const RED: &str = "\x1b[31m";

/// How long one `select!` tick waits before rechecking the approval broker.
const TICK: std::time::Duration = std::time::Duration::from_millis(15);

/// Beyond this many characters a tool result collapses to its head and a
/// truncation marker, so one large output never floods the scrollback.
const COLLAPSED_TOOL_RESULT: usize = 160;

/// How often, in milliseconds, an armed `select!` checks for the line the
/// reader task is holding.
/// What the host installed for the session, beyond the shared runtime.
pub struct ChatOptions {
    /// Directory `checkpoints` and `memory` read from.
    pub data_dir: PathBuf,
    /// Scope `/memory` lists.
    pub memory_scope: Scope,
    /// Optional project name `/memory` filters by.
    pub project: String,
}

impl ChatOptions {
    /// Options rooted at `data_dir` with a user-scoped memory view.
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            memory_scope: Scope::User,
            project: String::new(),
        }
    }
}

/// The handles one session shares with every turn it drives.
struct Session<'a> {
    runner: &'a Arc<Runner>,
    broker: &'a Option<Arc<ApprovalBroker>>,
    tools: &'a ToolRegistry,
    options: &'a ChatOptions,
    workspace: &'a Path,
    /// The run id of the last completed turn; `/checkpoints` defaults to it.
    last_run: Option<RunId>,
}

/// Runs one interactive session over process stdin/stdout.
///
/// The binary's entry point; identical to [`run_session`] but reading real
/// stdin through the blocking [`StdIn`] source so no async reactor is needed
/// on the reader thread.
#[allow(clippy::too_many_arguments)]
pub async fn run_stdio<W>(
    runner: Arc<Runner>,
    broker: Option<Arc<ApprovalBroker>>,
    tools: ToolRegistry,
    options: ChatOptions,
    workspace: &Path,
    home: Option<&Path>,
    writer: W,
) -> anyhow::Result<Option<RunId>>
where
    W: AsyncWrite + Unpin,
{
    run_with_source(
        runner,
        broker,
        tools,
        options,
        workspace,
        home,
        Box::new(StdIn),
        writer,
    )
    .await
}

/// Runs one interactive session until EOF or `/exit`.
///
/// `broker` is the very broker the runner's gates consult, so an approval the
/// run submits appears as a pending request the session can answer inline.
/// Returns the run id of the last completed turn, if any.
#[allow(clippy::too_many_arguments)]
pub async fn run_session<R, W>(
    runner: Arc<Runner>,
    broker: Option<Arc<ApprovalBroker>>,
    tools: ToolRegistry,
    options: ChatOptions,
    workspace: &Path,
    home: Option<&Path>,
    reader: R,
    writer: W,
) -> anyhow::Result<Option<RunId>>
where
    R: AsyncBufRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin,
{
    run_with_source(
        runner,
        broker,
        tools,
        options,
        workspace,
        home,
        Box::new(Scripted(reader)),
        writer,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_with_source<W: AsyncWrite + Unpin>(
    runner: Arc<Runner>,
    broker: Option<Arc<ApprovalBroker>>,
    tools: ToolRegistry,
    options: ChatOptions,
    workspace: &Path,
    home: Option<&Path>,
    source: Box<dyn LineSource>,
    mut writer: W,
) -> anyhow::Result<Option<RunId>> {
    let reader = spawn_reader(source);
    let mut session = Session {
        runner: &runner,
        broker: &broker,
        tools: &tools,
        options: &options,
        workspace,
        last_run: None,
    };

    {
        greet(
            &mut writer,
            &runner,
            &tools,
            workspace,
            &options,
            custom_command_count(workspace),
        )
        .await?;
        let mut carry: Option<String> = None;
        loop {
            writer.write_all(b"\x1b[1myou>\x1b[0m ").await?;
            writer.flush().await?;
            let line = match carry.take() {
                Some(line) => line,
                None => match reader.read_line().await? {
                    Some(line) => line,
                    None => {
                        writer.write_all(b"\n").await?;
                        break;
                    }
                },
            };
            let line = line.trim().to_string();
            if line.is_empty() {
                continue;
            }
            match dispatch(&mut session, &reader, &mut writer, &line, home).await? {
                Control::Continue(turn) => {
                    if turn.run.is_some() {
                        session.last_run = turn.run;
                    }
                    carry = turn.carry;
                }
                Control::Exit => break,
            }
        }
        writer.write_all(b"\x1b[2mbye\x1b[0m\n").await?;
        writer.flush().await?;
    }
    reader.shutdown();
    Ok(session.last_run)
}

/// What one turn leaves for the prompt loop.
struct Turn {
    /// The run just driven, if it started.
    run: Option<RunId>,
    /// A line read before the run's first event, replayed to the next prompt.
    carry: Option<String>,
}

/// How the prompt loop proceeds after one line.
enum Control {
    /// Keep reading; `turn.carry` is replayed before the next prompt.
    Continue(Turn),
    /// Leave the session.
    Exit,
}

/// Handles one input line: built-in slash, custom command, or a model turn.
async fn dispatch<W: AsyncWrite + Unpin>(
    session: &mut Session<'_>,
    reader: &ReaderTask,
    writer: &mut W,
    line: &str,
    home: Option<&Path>,
) -> anyhow::Result<Control> {
    if let Some(command) = line.strip_prefix('/') {
        let (name, args) = split_slash(command);
        match handle_builtin(
            writer,
            session.tools,
            session.options,
            session.last_run.as_ref(),
            name,
            args,
        )
        .await?
        {
            Slash::Exit => return Ok(Control::Exit),
            Slash::Done => {
                return Ok(Control::Continue(Turn {
                    run: None,
                    carry: None,
                }));
            }
            Slash::Custom => {}
        }
        return match crate::expand_command(session.workspace, home, name, args) {
            Ok(expanded) => {
                write_status(writer, "custom", name).await?;
                let turn = drive_turn(session, reader, writer, &expanded).await?;
                Ok(Control::Continue(turn))
            }
            Err(error) => {
                report_error(writer, &error).await?;
                Ok(Control::Continue(Turn {
                    run: None,
                    carry: None,
                }))
            }
        };
    }
    let turn = drive_turn(session, reader, writer, line).await?;
    Ok(Control::Continue(turn))
}

/// The session's single input owner.
///
/// A dedicated thread blocks on the source and forwards lines to the session,
/// so a single-threaded executor keeps driving the model while stdin is idle,
/// and no read future is ever cancelled, so no line can be lost. The session
/// only ever reads this queue, in order: a line the turn driver leaves unread
/// stays for the next prompt.
struct ReaderTask {
    queue: std::sync::mpsc::Receiver<String>,
    pending: std::sync::Mutex<std::collections::VecDeque<String>>,
    eof: Arc<std::sync::atomic::AtomicBool>,
    shutdown: Option<std::sync::mpsc::Sender<()>>,
    _join: Option<std::thread::JoinHandle<()>>,
}

impl ReaderTask {
    /// Waits for the next line, or `None` once the input closed.
    async fn read_line(&self) -> anyhow::Result<Option<String>> {
        if let Ok(mut pending) = self.pending.lock()
            && let Some(line) = pending.pop_front()
        {
            return Ok(Some(line));
        }
        loop {
            match self.queue.try_recv() {
                Ok(line) => return Ok(Some(line)),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return Ok(None),
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    if self.eof.load(std::sync::atomic::Ordering::SeqCst) {
                        return Ok(None);
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                }
            }
        }
    }

    /// Polls for a line, waiting at most `wait` before returning `None`.
    ///
    /// Returns `Some(Some(line))` for a line and `Some(None)` for EOF.
    /// Returns a line to the front of the queue (e.g. a mid-turn non-control).
    fn putback(&self, line: String) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.push_front(line);
        }
    }

    /// Non-blocking peek for a line during a turn.
    ///
    /// Never waits, so a `select!` arm using it can be re-created cheaply on
    /// every loop pass without spinning on a dropped timer; the turn loop's
    /// own small sleep paces the polling.
    fn try_line(&self) -> Option<Option<String>> {
        if let Ok(mut pending) = self.pending.lock()
            && let Some(line) = pending.pop_front()
        {
            return Some(Some(line));
        }
        match self.queue.try_recv() {
            Ok(line) => Some(Some(line)),
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                if self.eof.load(std::sync::atomic::Ordering::SeqCst) {
                    Some(None)
                } else {
                    None
                }
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(None),
        }
    }

    fn shutdown(&self) {
        if let Some(stop) = &self.shutdown {
            let _ = stop.send(());
        }
    }
}

/// A blocking line source the reader thread pulls from.
///
/// The tests feed a `&[u8]` script and the binary feeds real stdin; both block
/// on their own thread without needing the async reactor.
pub trait LineSource: Send + 'static {
    /// Returns the next line without its terminator, or `None` at EOF.
    fn next_line(&mut self) -> Option<String>;
}

/// Adapts any [`AsyncBufRead`] to a [`LineSource`] for scripted input.
pub struct Scripted<R>(pub R);

impl<R: AsyncBufRead + Unpin + Send + 'static> LineSource for Scripted<R> {
    fn next_line(&mut self) -> Option<String> {
        // A whole in-memory script is available synchronously, so one poll
        // drains as much as needed.
        let mut scratch = String::new();
        match read_one_blocking(&mut self.0, &mut scratch) {
            Read::Line => Some(scratch.trim_end_matches(['\n', '\r']).to_string()),
            Read::Eof => None,
        }
    }
}

/// Adapts process stdin to a [`LineSource`] using std blocking IO.
pub struct StdIn;

impl LineSource for StdIn {
    fn next_line(&mut self) -> Option<String> {
        use std::io::BufRead;
        let mut scratch = String::new();
        match std::io::stdin().lock().read_line(&mut scratch) {
            Ok(0) => None,
            Ok(_) => Some(scratch.trim_end_matches(['\n', '\r']).to_string()),
            Err(_) => None,
        }
    }
}

fn spawn_reader(source: Box<dyn LineSource>) -> ReaderTask {
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let (shutdown, stop) = std::sync::mpsc::channel::<()>();
    let eof = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let eof_thread = Arc::clone(&eof);
    let mut source = source;
    let handle = std::thread::spawn(move || {
        loop {
            if stop.try_recv().is_ok() {
                return;
            }
            // The source blocks on its own; `stop` is checked per line.
            match source.next_line() {
                Some(line) => {
                    if tx.send(line).is_err() {
                        return;
                    }
                }
                None => {
                    eof_thread.store(true, std::sync::atomic::Ordering::SeqCst);
                    return;
                }
            }
        }
    });

    ReaderTask {
        queue: rx,
        pending: std::sync::Mutex::new(std::collections::VecDeque::new()),
        eof,
        shutdown: Some(shutdown),
        _join: Some(handle),
    }
}

/// How one blocking read on the reader thread ended.
enum Read {
    Line,
    Eof,
}

/// Reads one line into `scratch`, polling `stop` between polls.
///
/// The read itself runs on a current-thread executor driven by a no-op waker,
/// so it parks the calling thread only for as long as the source is pending;
/// there is no other task to starve because this is a real OS thread.
fn read_one_blocking<R: AsyncBufRead + Unpin>(reader: &mut R, scratch: &mut String) -> Read {
    use std::task::Context;
    let waker = std::task::Waker::noop();
    let mut cx = Context::from_waker(waker);
    // `Lines::next_line` borrows the reader per awaited call, which is exactly
    // what we want on this dedicated thread.
    let mut fut = std::pin::pin!(reader.read_line(scratch));
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(Ok(0)) => return Read::Eof,
            Poll::Ready(Ok(_)) => return Read::Line,
            Poll::Ready(Err(_)) => return Read::Eof,
            Poll::Pending => {
                // The poll registered the no-op waker; nothing else can wake
                // it on this thread, so briefly sleep and poll again. This is
                // the only place stdin blocking is bridged into the dead
                // simple "read a line" contract, and it runs off-executor.
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }
}

/// What a slash line asked the session to do.
enum Slash {
    /// Leave the session.
    Exit,
    /// The line was handled locally.
    Done,
    /// Not a built-in; try the custom command catalog.
    Custom,
}

/// Handles a built-in slash command.
async fn handle_builtin<W: AsyncWrite + Unpin>(
    writer: &mut W,
    tools: &ToolRegistry,
    options: &ChatOptions,
    last_run: Option<&RunId>,
    name: &str,
    args: &str,
) -> anyhow::Result<Slash> {
    match name {
        "exit" | "quit" => return Ok(Slash::Exit),
        "help" => write_help(writer).await?,
        "tools" => write_tools(writer, tools).await?,
        "memory" => write_memory(writer, options).await?,
        "checkpoints" => {
            let run_id = if args.is_empty() {
                last_run.map(|run| run.0.clone())
            } else {
                Some(args.to_string())
            };
            match run_id {
                Some(run_id) => write_checkpoints(writer, options, &run_id).await?,
                None => writer.write_all(b"usage: /checkpoints <run_id>\n").await?,
            }
        }
        "clear" => writer.write_all(b"\x1b[2J\x1b[H").await?,
        _ => return Ok(Slash::Custom),
    }
    Ok(Slash::Done)
}

/// Splits `/name rest of line` into the bare name and its argument text.
fn split_slash(command: &str) -> (&str, &str) {
    let command = command.trim_start();
    match command.find(char::is_whitespace) {
        Some(at) => (&command[..at], command[at..].trim()),
        None => (command, ""),
    }
}

async fn greet<W: AsyncWrite + Unpin>(
    writer: &mut W,
    runner: &Runner,
    tools: &ToolRegistry,
    workspace: &Path,
    options: &ChatOptions,
    custom: usize,
) -> anyhow::Result<()> {
    writer
        .write_all(b"\x1b[1mzenforge chat\x1b[0m \x1b[2m(streaming; /help for commands, Ctrl-D to quit)\x1b[0m\n")
        .await?;
    write_status_bar(writer, runner, tools, workspace, options, None, custom, 0).await
}

/// Renders the one-line bar: state, workspace, tools, memories, custom
/// commands and the active run.
#[allow(clippy::too_many_arguments)]
async fn write_status_bar<W: AsyncWrite + Unpin>(
    writer: &mut W,
    runner: &Runner,
    tools: &ToolRegistry,
    workspace: &Path,
    options: &ChatOptions,
    run: Option<&RunId>,
    custom: usize,
    steps: u32,
) -> anyhow::Result<()> {
    let memories = FileStore::new(options.data_dir.join(".zenforge-memory"))
        .list(options.memory_scope, &options.project)
        .await
        .map(|entries| entries.len())
        .unwrap_or(0);
    let state = match run {
        Some(run) if runner.is_running(run) => "live",
        _ => "idle",
    };
    let run = run.map(|run| run.0.as_str()).unwrap_or("-");
    let bar = format!(
        "{CYAN}[{state}{RESET} {DIM}ws={} tools={} memories={memories} slash={custom} run={run} steps={steps}{RESET}{CYAN}]{RESET}\n",
        workspace.display(),
        tools.names().len(),
    );
    writer.write_all(bar.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

async fn write_status<W: AsyncWrite + Unpin>(
    writer: &mut W,
    label: &str,
    what: &str,
) -> anyhow::Result<()> {
    let line = format!("{DIM}{label}: {what}{RESET}\n");
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

async fn report_error<W: AsyncWrite + Unpin>(
    writer: &mut W,
    error: &anyhow::Error,
) -> anyhow::Result<()> {
    let message = format!("{error:#}");
    let line = format!(
        "{RED}error: {}{RESET}\n",
        one_line(&message, COLLAPSED_TOOL_RESULT)
    );
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

async fn write_help<W: AsyncWrite + Unpin>(writer: &mut W) -> anyhow::Result<()> {
    let help = "\
/help               show this help
/tools              list the registered tools
/memory             list the known memories
/checkpoints <run>  list a run's checkpoints (the last run if omitted)
/clear              clear the screen
/exit               leave the session (Ctrl-D also exits)
Ctrl-C              cancel the in-flight run
[other]             any custom command under .zenforge/commands expands and runs
";
    writer.write_all(help.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

async fn write_tools<W: AsyncWrite + Unpin>(
    writer: &mut W,
    tools: &ToolRegistry,
) -> anyhow::Result<()> {
    let mut names = tools.names();
    names.sort_unstable();
    if names.is_empty() {
        writer
            .write_all(b"\x1b[2mno tools registered\x1b[0m\n")
            .await?;
    }
    for name in names {
        if let Some(tool) = tools.get(name) {
            let line = format!("{BOLD}{name}{RESET}: {}\n", tool_description(tool.as_ref()));
            writer.write_all(line.as_bytes()).await?;
        }
    }
    writer.flush().await?;
    Ok(())
}

fn tool_description(tool: &dyn Tool) -> String {
    tool.description().to_string()
}

async fn write_memory<W: AsyncWrite + Unpin>(
    writer: &mut W,
    options: &ChatOptions,
) -> anyhow::Result<()> {
    let store = FileStore::new(options.data_dir.join(".zenforge-memory"));
    let entries: Vec<Entry> = store
        .list(options.memory_scope, &options.project)
        .await
        .context("list memories")?;
    if entries.is_empty() {
        writer.write_all(b"\x1b[2mno memories\x1b[0m\n").await?;
    }
    for entry in entries {
        let line = format!(
            "[{}] {}\n",
            entry.scope,
            one_line(&entry.text, COLLAPSED_TOOL_RESULT)
        );
        writer.write_all(line.as_bytes()).await?;
    }
    writer.flush().await?;
    Ok(())
}

async fn write_checkpoints<W: AsyncWrite + Unpin>(
    writer: &mut W,
    options: &ChatOptions,
    run_id: &str,
) -> anyhow::Result<()> {
    let store = SqliteStore::open(options.data_dir.join("zenforge.db"))?;
    let rows = crate::list_checkpoints(&store, run_id).await?;
    if rows.is_empty() {
        let line = format!("{DIM}no checkpoints for run {run_id}{RESET}\n");
        writer.write_all(line.as_bytes()).await?;
    }
    for row in rows {
        let line = format!("seq {} {} messages={}\n", row.seq, row.state, row.messages);
        writer.write_all(line.as_bytes()).await?;
    }
    writer.flush().await?;
    Ok(())
}

/// Drives one model turn, streaming its events into `writer`.
///
/// The run's completion, its event stream, input polling and the approval
/// broker are `select!`ed together, so every delta, tool entry, cancellation
/// or approval is answered while the run is in flight. The loop exits the
/// instant the run settles; events it emitted just before finishing are then
/// drained (memory only, never the input) so the tail still paints in order.
/// Returns the run's id, or `None` when the input closed mid-turn.
async fn drive_turn<W: AsyncWrite + Unpin>(
    session: &Session<'_>,
    reader: &ReaderTask,
    writer: &mut W,
    prompt: &str,
) -> anyhow::Result<Turn> {
    let runner = session.runner;
    let run_id = RunId::new();
    let mut events = runner.subscribe();
    // Registered before the run starts so an early Ctrl-C reaches the token.
    let registration = runner.pre_register(&run_id);
    write_status(writer, "run", &run_id.0).await?;

    let driving = {
        let runner = Arc::clone(runner);
        let run_id = run_id.clone();
        let prompt = prompt.to_string();
        let token = registration.token().clone();
        let joined = tokio::spawn(async move {
            let _registration = token;
            runner.run_with_id(run_id, &prompt).await
        });
        async move {
            joined
                .await
                .map_err(|error| anyhow::anyhow!("run task failed to join: {error}"))
                .and_then(|result| result.map_err(anyhow::Error::from))
        }
    };
    tokio::pin!(driving);

    let mut paint = Paint::default();
    // A single sleep that is re-created only after firing; `interval` would
    // be ready on every poll after its first tick and starve the other arms.
    let approval_sleep = tokio::time::sleep(TICK);
    tokio::pin!(approval_sleep);
    // The reader runs on its own thread, so polling it here is cheap and
    // cancel-safe; it never blocks the executor.
    let outcome = loop {
        // Let the spawned run task make progress before sampling inputs.
        tokio::select! {
            biased;
            done = &mut driving => break done,
            record = events.recv() => {
                match record {
                    Ok(record) => render_event(writer, &record.event, &mut paint).await?,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {}
                }
            }
            _ = tokio::time::sleep(std::time::Duration::from_millis(5)) => {
                match reader.try_line() {
                    // Ctrl-C arrives as one character; `/cancel` is the
                    // scripted stand-in for a terminal that cannot deliver it.
                    Some(Some(line))
                        if line.trim() == "\u{3}" || line.trim() == "/cancel" =>
                    {
                        write_status(writer, "cancelled", &run_id.0).await?;
                        runner.cancel_run(&run_id);
                    }
                    Some(Some(line)) => {
                        // A line typed mid-turn that is not a control command
                        // goes back to the queue for the next prompt, so piped
                        // input is never swallowed by a running turn.
                        reader.putback(line);
                    }
                    Some(None) => {
                        // EOF mid-turn: let the run finish; the next prompt
                        // read sees the closed input and ends the session.
                    }
                    // Nothing typed yet: let the run keep going.
                    None => {}
                }
            }
            _ = &mut approval_sleep => {
                if let Some(request) = pending(session.broker) {
                    answer_approval(session.broker, writer, reader, &request).await?;
                }
                approval_sleep
                    .as_mut()
                    .reset(tokio::time::Instant::now() + TICK);
            }
        }
    };

    // Stop observing the run the instant it settles, then paint its buffered
    // tail (the durable ledger remains the source of truth; this is cosmetic).
    while let Ok(record) = events.try_recv() {
        render_event(writer, &record.event, &mut paint).await?;
    }
    paint.finish(writer).await?;

    write_status_bar(
        writer,
        runner,
        session.tools,
        session.workspace,
        session.options,
        Some(&run_id),
        custom_command_count(session.workspace),
        paint.steps,
    )
    .await?;

    // The run's id is reported even after EOF so the prompt loop records it.
    if let Err(error) = &outcome {
        let message = format!("{error:#}");
        if message.contains("cancelled") {
            writer.write_all(b"\x1b[31mrun cancelled\x1b[0m\n").await?;
        } else {
            let line = format!(
                "{RED}run failed: {}{RESET}\n",
                one_line(&message, COLLAPSED_TOOL_RESULT)
            );
            writer.write_all(line.as_bytes()).await?;
        }
        writer.flush().await?;
    }
    Ok(Turn {
        run: Some(run_id),
        carry: None,
    })
}

/// Waits for the first pending approval request.
///
/// The broker has no notification hook; the interval keeps a quiet run from
/// spinning while still surfacing a request promptly.
/// The next request a broker has pending, if any.
fn pending(broker: &Option<Arc<ApprovalBroker>>) -> Option<ApprovalRequest> {
    broker.as_ref()?.pending().into_iter().next()
}

/// Asks the operator to decide one pending request inline.
async fn answer_approval<W: AsyncWrite + Unpin>(
    broker: &Option<Arc<ApprovalBroker>>,
    writer: &mut W,
    reader: &ReaderTask,
    request: &zf_approval::ApprovalRequest,
) -> anyhow::Result<()> {
    let Some(broker) = broker else {
        return Ok(());
    };
    let mut attempt = 0;
    let decision = loop {
        let prompt = format!(
            "{BOLD}approval needed{RESET} {} [y/a/n]: ",
            one_line(&request.reason, 80)
        );
        writer.write_all(prompt.as_bytes()).await?;
        writer.flush().await?;
        let answer = match reader.read_line().await? {
            Some(line) => line,
            None => {
                break ApprovalDecision::Denied {
                    reason: "session ended before the request was answered".into(),
                };
            }
        };
        match answer.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => break ApprovalDecision::Approved,
            "a" | "always" => break ApprovalDecision::ApprovedForSession,
            "n" | "no" => {
                break ApprovalDecision::Denied {
                    reason: "denied by the operator".into(),
                };
            }
            _ => {
                attempt += 1;
                writer
                    .write_all(b"\x1b[2manswer y (once), a (always) or n (never)\x1b[0m\n")
                    .await?;
                if attempt >= 3 {
                    break ApprovalDecision::Denied {
                        reason: "no valid approval answer".into(),
                    };
                }
            }
        }
    };
    let label = match &decision {
        ApprovalDecision::Approved => "approved",
        ApprovalDecision::ApprovedForSession => "approved for session",
        ApprovalDecision::Denied { .. } => "denied",
    };
    write_status(writer, "approval", label).await?;
    let _ = broker.resolve(&request.id, decision, Approver::User);
    Ok(())
}

/// Streaming state one turn's renderer carries between events.
#[derive(Default)]
struct Paint {
    /// Whether an assistant line is open (a streamed delta started it).
    streaming: bool,
    /// Tool calls the turn has announced.
    steps: u32,
}

impl Paint {
    /// Closes an open streamed line, if any.
    async fn finish<W: AsyncWrite + Unpin>(&mut self, writer: &mut W) -> anyhow::Result<()> {
        if self.streaming {
            writer.write_all(b"\n").await?;
            writer.flush().await?;
            self.streaming = false;
        }
        Ok(())
    }
}

/// Renders one event into the terminal.
async fn render_event<W: AsyncWrite + Unpin>(
    writer: &mut W,
    event: &Event,
    paint: &mut Paint,
) -> anyhow::Result<()> {
    match event {
        Event::ModelDelta { content } => {
            if !paint.streaming {
                paint.streaming = true;
                writer.write_all(b"\x1b[1massistant>\x1b[0m ").await?;
            }
            writer.write_all(content.as_bytes()).await?;
        }
        Event::ToolCall { name, args, .. } => {
            paint.steps += 1;
            paint.finish(writer).await?;
            let args = serde_json::to_string(args).unwrap_or_else(|_| "{}".into());
            let line = format!(
                "{DIM}\u{25b8} tool{RESET} {BOLD}{name}{RESET}{DIM}({}){RESET}\n",
                one_line(&args, COLLAPSED_TOOL_RESULT),
            );
            writer.write_all(line.as_bytes()).await?;
        }
        Event::ToolResult {
            output, is_error, ..
        } => {
            let marker = if *is_error { "\u{2717}" } else { "\u{2713}" };
            let tint = if *is_error { RED } else { DIM };
            let line = format!(
                "{tint}  {marker} {}{RESET}\n",
                one_line(output, COLLAPSED_TOOL_RESULT),
            );
            writer.write_all(line.as_bytes()).await?;
        }
        Event::ModelResponse { .. } | Event::RunCancelled { .. } => {}
        Event::RunCompleted { content } => {
            if paint.streaming {
                // The deltas already printed this text live; just close the
                // line so the assembled message is not shown twice.
                writer.write_all(b"\n").await?;
                paint.streaming = false;
            } else {
                let line = format!("{BOLD}assistant>{RESET} {}\n", content.trim());
                writer.write_all(line.as_bytes()).await?;
            }
        }
        Event::RunFailed { error } => {
            paint.finish(writer).await?;
            let line = format!(
                "{RED}run failed: {}{RESET}\n",
                one_line(error, COLLAPSED_TOOL_RESULT)
            );
            writer.write_all(line.as_bytes()).await?;
        }
        _ => {}
    }
    writer.flush().await?;
    Ok(())
}

/// Collapses `text` to one line of at most `limit` characters.
fn one_line(text: &str, limit: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= limit {
        return flat;
    }
    let head: String = flat.chars().take(limit).collect();
    format!("{head}\u{2026}")
}

/// How many custom slash commands the workspace catalog defines.
fn custom_command_count(workspace: &Path) -> usize {
    crate::list_commands(workspace, crate::user_home().as_deref())
        .map(|listing| {
            listing
                .lines()
                .filter(|line| line.trim_start().starts_with('/'))
                .count()
        })
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;
