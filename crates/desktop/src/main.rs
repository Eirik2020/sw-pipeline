//! `sw-pipeline`: the editor as a desktop program. It runs the same headless backend as
//! `sw-server` on a free local port, shows the web editor in its own window, and gives the
//! backend system Open and Save dialogs. The editor itself is unchanged: it still talks only
//! to the HTTP API, so this shell can be dropped or replaced.
//!
//!   sw-pipeline [FILE.toml]

use std::path::PathBuf;
use std::sync::Arc;
use sw_server::{start, Options, Pick, Picker};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::unix::WindowExtUnix;
use tao::window::WindowBuilder;
use wry::{WebViewBuilder, WebViewBuilderExtUnix};

async fn pick(request: Pick) -> Option<PathBuf> {
    let dialog = rfd::AsyncFileDialog::new().add_filter("Pipeline", &["toml"]);
    let with_dir = |d: rfd::AsyncFileDialog, dir: Option<PathBuf>| match dir {
        Some(dir) if dir.is_dir() => d.set_directory(dir),
        _ => d,
    };
    let handle = match request {
        Pick::Open { dir } => with_dir(dialog.set_title("Open pipeline"), dir).pick_file().await,
        Pick::Save { dir, name } => {
            let dialog = with_dir(dialog.set_title("Save pipeline as"), dir);
            let dialog = match name {
                Some(name) if !name.is_empty() => dialog.set_file_name(name),
                _ => dialog.set_file_name("pipeline.toml"),
            };
            dialog.save_file().await
        }
    };
    handle.map(|h| h.path().to_path_buf())
}

fn main() {
    let mut opts = Options::defaults();
    if let Some(file) = std::env::args().nth(1) {
        opts.pipeline = PathBuf::from(file);
    }
    if opts.web.is_none() {
        eprintln!("sw-pipeline: the editor is not built yet. Run ./run.sh, or `npm run build` in web/.");
        std::process::exit(2);
    }
    let picker: Picker = Arc::new(|request| Box::pin(pick(request)));
    opts.picker = Some(picker);
    opts.port = 0;
    let pipeline = opts.pipeline.clone();

    let runtime = tokio::runtime::Runtime::new().expect("async runtime starts");
    let (addr, _server) = runtime.block_on(start(opts)).unwrap_or_else(|e| {
        eprintln!("sw-pipeline: cannot start with {}: {e}", pipeline.display());
        std::process::exit(2);
    });
    eprintln!("sw-pipeline: backend on http://{addr}");

    let event_loop = EventLoopBuilder::<String>::with_user_event().build();
    let window = WindowBuilder::new()
        .with_title("sw-pipeline")
        .with_inner_size(LogicalSize::new(1500.0, 900.0))
        .build(&event_loop)
        .expect("window opens");
    let titles = event_loop.create_proxy();
    // The web view's own data (local storage, caches) goes in the factory too, when there is one.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let data = pipeline::factory::Factory::locate(&root).map(|f| f.root.join("editor"));
    if let Some(dir) = &data {
        // WebKit keeps its cache under XDG_CACHE_HOME, apart from the data directory.
        std::env::set_var("XDG_CACHE_HOME", dir.join("cache"));
    }
    let mut web_context = wry::WebContext::new(data);
    let _webview = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_url(format!("http://{addr}"))
        .with_document_title_changed_handler(move |title| {
            let _ = titles.send_event(title);
        })
        .build_gtk(window.default_vbox().expect("window has a content box"))
        .expect("webview starts");

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(title) => window.set_title(&title),
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                *control_flow = ControlFlow::Exit
            }
            _ => {}
        }
    });
}
