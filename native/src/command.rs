//! Persistent WASI command instances. Pipes are private to each command.
use serde::Deserialize;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use wasmtime::{Module, Store, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::{
    cli::{AsyncStdinStream, AsyncStdoutStream},
    p1::WasiP1Ctx,
    WasiCtxBuilder,
};

#[derive(Deserialize)]
pub struct Launch {
    pub module: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub preopens: HashMap<String, String>,
    #[serde(default)]
    pub writable: Vec<String>,
}
struct State {
    wasi: WasiP1Ctx,
    limits: StoreLimits,
}
struct Command {
    input: tokio::sync::mpsc::UnboundedSender<String>,
    events: Arc<Mutex<VecDeque<serde_json::Value>>>,
    stop: tokio::sync::watch::Sender<bool>,
    done: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}
static NEXT: AtomicI64 = AtomicI64::new(1);
static COMMANDS: OnceLock<Mutex<HashMap<i64, Arc<Command>>>> = OnceLock::new();
static CACHE: OnceLock<crate::compiled_cache::CompilationCache<Module>> = OnceLock::new();
fn commands() -> &'static Mutex<HashMap<i64, Arc<Command>>> {
    COMMANDS.get_or_init(Default::default)
}
fn executor() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("command executor")
    })
}
fn event(events: &Arc<Mutex<VecDeque<serde_json::Value>>>, value: serde_json::Value) {
    events.lock().unwrap().push_back(value);
}
async fn output(
    stream: tokio::io::DuplexStream,
    kind: &'static str,
    events: Arc<Mutex<VecDeque<serde_json::Value>>>,
) {
    let mut lines = BufReader::new(stream).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        event(&events, serde_json::json!({"type":kind,"line":line}));
    }
}
pub fn start(launch: Launch) -> Result<i64, String> {
    let _entered = executor().enter();
    let engine = crate::component::get_engine();
    let bytes = std::fs::read(&launch.module).map_err(|e| e.to_string())?;
    let module = CACHE.get_or_init(Default::default).acquire(
        &bytes,
        engine.precompile_compatibility_hash(),
        "command",
        |bytes| unsafe { Module::deserialize(engine, bytes) }.map_err(|e| e.to_string()),
        || Module::new(engine, &bytes).map_err(|e| e.to_string()),
        |module| module.serialize().map_err(|e| e.to_string()),
    )?;
    let (stdin, guest_stdin) = tokio::io::duplex(64 << 10);
    let (guest_stdout, stdout) = tokio::io::duplex(64 << 10);
    let (guest_stderr, stderr) = tokio::io::duplex(64 << 10);
    let mut builder = WasiCtxBuilder::new();
    builder.args(&launch.args);
    for (key, value) in &launch.env {
        builder.env(key, value);
    }
    for (guest, host) in &launch.preopens {
        let permissions = if launch.writable.contains(guest) {
            wasmtime_wasi::FsPerms::ReadWrite
        } else {
            wasmtime_wasi::FsPerms::ReadOnly
        };
        builder
            .preopened_dir(host, guest, permissions)
            .map_err(|e| e.to_string())?;
    }
    builder
        .stdin(AsyncStdinStream::new(guest_stdin))
        .stdout(AsyncStdoutStream::new(64 << 10, guest_stdout))
        .stderr(AsyncStdoutStream::new(64 << 10, guest_stderr));
    let mut store = Store::new(
        engine,
        State {
            wasi: builder.build_p1(),
            limits: StoreLimitsBuilder::new().memory_size(256 << 20).build(),
        },
    );
    store.limiter(|state| &mut state.limits);
    store.epoch_deadline_async_yield_and_update(1);
    store.set_epoch_deadline(1);
    let mut linker = wasmtime::Linker::new(engine);
    wasmtime_wasi::p1::add_to_linker_async(&mut linker, |state: &mut State| &mut state.wasi)
        .map_err(|e| e.to_string())?;
    let pre = linker.instantiate_pre(&module).map_err(|e| e.to_string())?;
    let (input, mut messages) = tokio::sync::mpsc::unbounded_channel::<String>();
    let (stop, mut stopped) = tokio::sync::watch::channel(false);
    let (finished, done) = std::sync::mpsc::channel();
    let events = Arc::new(Mutex::new(VecDeque::new()));
    let command = Arc::new(Command {
        input,
        events: events.clone(),
        stop,
        done: Mutex::new(Some(done)),
    });
    let handle = NEXT.fetch_add(1, Ordering::Relaxed);
    commands().lock().unwrap().insert(handle, command);
    executor().spawn(async move {
        let out = tokio::spawn(output(stdout, "stdout", events.clone()));
        let err = tokio::spawn(output(stderr, "stderr", events.clone()));
        let writer = tokio::spawn(async move {
            let mut stdin = stdin;
            while let Some(message) = messages.recv().await {
                if stdin.write_all(message.as_bytes()).await.is_err()
                    || stdin.write_all(b"\n").await.is_err()
                {
                    break;
                }
            }
        });
        let run = async {
            let instance = pre.instantiate_async(&mut store).await?;
            let main = instance.get_typed_func::<(), ()>(&mut store, "_start")?;
            main.call_async(&mut store, ()).await
        };
        let result = tokio::select! {
            result = run => result.map_err(|e| e.to_string()),
            _ = stopped.changed() => Ok(()),
        };
        writer.abort();
        drop(store);
        let _ = out.await;
        let _ = err.await;
        event(
            &events,
            serde_json::json!({"type":"exit","error":result.err()}),
        );
        drop(module);
        let _ = finished.send(());
    });
    Ok(handle)
}
pub fn send(handle: i64, message: String) -> Result<(), String> {
    commands()
        .lock()
        .unwrap()
        .get(&handle)
        .ok_or("Command is closed")?
        .input
        .send(message)
        .map_err(|_| "Command input is closed".into())
}
pub fn poll(handle: i64) -> Result<serde_json::Value, String> {
    let command = commands()
        .lock()
        .unwrap()
        .get(&handle)
        .cloned()
        .ok_or("Command is closed")?;
    let values: Vec<_> = command.events.lock().unwrap().drain(..).collect();
    Ok(serde_json::json!(values))
}
pub fn stop(handle: i64) -> Result<(), String> {
    let command = commands().lock().unwrap().remove(&handle);
    if let Some(command) = command {
        let _ = command.stop.send(true);
        if let Some(done) = command.done.lock().unwrap().take() {
            done.recv().map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}
