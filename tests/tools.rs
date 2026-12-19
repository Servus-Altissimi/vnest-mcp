use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use rmcp::{
    RoleClient, ServiceExt,
    model::{CallToolRequestParams, CallToolResult},
    service::RunningService,
};
use serde_json::{Value, json};
use vnest_mcp::{Config, Endpoint, Error, Io, Request, Response, Server, Way};

const TESTED: [&str; 19] = [
    "apps",
    "clipboard",
    "files",
    "guest",
    "guests",
    "identity",
    "input",
    "install",
    "logcat",
    "macros",
    "network",
    "permissions",
    "props",
    "proxy",
    "screenshot",
    "shell",
    "status",
    "views",
    "vpn",
];

const STATE: &str = r#"{"api":1,"app":"0.1.0","mode":"plain","state":"running","why":null}"#;
const GUEST: &str = r#"{"id":"f2","name":"Second one","state":"stopped","why":null,"image":1,
"switches":{"clipboard":true,"folder":false,"su":true,"microphone":false,"gpu":false},
"identity":{"phone":"Pixel 4","ro.product.model":"Pixel 4","ro.serialno":"ABC123"},"memory_mb":0,
"gsf_id":"3912345678901234567"}"#;
const SERIAL: &[u8] = b"phone.test:5555\n";
const TAIL: &str = "set -o pipefail; n=$1; shift; /system/bin/logcat \"$@\" | tail -n \"$n\"";

type Routes<T> = Vec<(&'static str, Vec<Result<T, Error>>)>;

#[derive(Clone, Default)]
struct Fake {
    http: Arc<Mutex<Queues<Response>>>,
    adb: Arc<Mutex<Queues<Vec<u8>>>>,
    requests: Arc<Mutex<Vec<(Endpoint, Request)>>>,
    commands: Arc<Mutex<Vec<String>>>,
}

type Queues<T> = Vec<(&'static str, VecDeque<Result<T, Error>>)>;

fn queue<T>(routes: Routes<T>) -> Queues<T> {
    routes.into_iter().map(|(needle, answers)| (needle, answers.into())).collect()
}

fn next<T: Clone>(routes: &Mutex<Queues<T>>, line: &str) -> Option<Result<T, Error>> {
    let mut routes = routes.lock().unwrap();
    let (_, answers) = routes.iter_mut().find(|(needle, _)| line.contains(needle))?;
    if answers.len() > 1 { answers.pop_front() } else { answers.front().cloned() }
}

impl Fake {
    fn new(http: Routes<Response>) -> Self {
        Self::with(
            http,
            vec![
                ("get-serialno", vec![Ok(SERIAL.to_vec())]),
                ("forward --list", vec![Ok(Vec::new())]),
                ("forward tcp:0", vec![Ok(b"41234\n".to_vec())]),
                ("pm path", vec![Ok(b"package:/data/app/base.apk\n".to_vec())]),
                ("am start", vec![Ok(b"Status: ok\n".to_vec())]),
            ],
        )
    }

    fn with(http: Routes<Response>, adb: Routes<Vec<u8>>) -> Self {
        Self {
            http: Arc::new(Mutex::new(queue(http))),
            adb: Arc::new(Mutex::new(queue(adb))),
            ..Self::default()
        }
    }

    fn requests(&self) -> Vec<(Endpoint, Request)> {
        self.requests.lock().unwrap().clone()
    }

    fn targets(&self) -> Vec<String> {
        self.requests().into_iter().map(|(_, r)| format!("{} {}", r.method, r.target)).collect()
    }

    fn bodies(&self) -> Vec<Value> {
        self.requests()
            .into_iter()
            .filter_map(|(_, r)| serde_json::from_slice(&r.body).ok())
            .collect()
    }

    fn commands(&self) -> Vec<String> {
        self.commands.lock().unwrap().clone()
    }
}

impl Io for Fake {
    async fn http(&self, to: Endpoint, request: Request) -> Result<Response, Error> {
        let line = format!(
            "{} {} {}",
            request.method,
            request.target,
            String::from_utf8_lossy(&request.body)
        );
        self.requests.lock().unwrap().push((to, request));
        next(&self.http, &line)
            .unwrap_or_else(|| Err(Error::Transport(format!("fake has no route for {line}"))))
    }

    async fn adb(&self, args: Vec<String>, _timeout: Duration) -> Result<Vec<u8>, Error> {
        let line = args.join(" ");
        self.commands.lock().unwrap().push(line.clone());
        next(&self.adb, &line)
            .unwrap_or_else(|| Err(Error::Adb(format!("fake has no route for {line}"))))
    }
}

fn ok(body: &str) -> Result<Response, Error> {
    Ok(Response { status: 200, body: body.as_bytes().to_vec() })
}

fn status(code: u16, error: &str) -> Result<Response, Error> {
    Ok(Response { status: code, body: json!({ "error": error }).to_string().into_bytes() })
}

fn ran(code: i32, stdout: &str) -> Result<Response, Error> {
    ok(&json!({"code": code, "stdout": stdout, "stderr": "", "truncated": false}).to_string())
}

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("vnest-mcp-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn connect(fake: &Fake, shots: PathBuf) -> RunningService<RoleClient, ()> {
    connect_by(fake, shots, Way::Adb).await
}

async fn connect_by(fake: &Fake, shots: PathBuf, way: Way) -> RunningService<RoleClient, ()> {
    let (server_io, client_io) = tokio::io::duplex(1 << 16);
    let server = Server::new(fake.clone(), Config { shots, pace: Duration::ZERO, way });
    tokio::spawn(async move {
        if let Ok(running) = server.serve(server_io).await {
            let _ = running.waiting().await;
        }
    });
    ().serve(client_io).await.expect("client connects")
}

async fn call(fake: &Fake, name: &'static str, args: Value) -> CallToolResult {
    call_in(fake, name, args, PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("vnest-mcp-shots"))
        .await
}

async fn call_in(fake: &Fake, name: &'static str, args: Value, shots: PathBuf) -> CallToolResult {
    let client = connect(fake, shots).await;
    let params = CallToolRequestParams::new(name)
        .with_arguments(args.as_object().expect("object args").clone());
    client.call_tool(params).await.expect("tool call answers")
}

async fn data(fake: &Fake, name: &'static str, args: Value) -> Value {
    let result = call(fake, name, args).await;
    assert_ne!(result.is_error, Some(true), "{name} failed: {}", text(&result));
    result.structured_content.expect("structured content")
}

async fn failure(fake: &Fake, name: &'static str, args: Value) -> String {
    let result = call(fake, name, args).await;
    assert_eq!(result.is_error, Some(true), "{name} should fail");
    text(&result)
}

fn text(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|c| c.as_text().map(|t| t.text.clone()))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn registers_tested_tools() {
    let client = connect(&Fake::default(), scratch("registers")).await;
    let tools = client.list_all_tools().await.expect("tools/list");
    let mut names: Vec<_> = tools.iter().map(|t| t.name.to_string()).collect();
    names.sort();
    assert_eq!(names, TESTED);
    for tool in &tools {
        assert!(
            tool.annotations.as_ref().and_then(|a| a.title.as_ref()).is_some(),
            "{} has no title",
            tool.name
        );
        assert!(tool.output_schema.is_some(), "{} has no output schema", tool.name);
    }
    let read_only = |name: &str| {
        tools
            .iter()
            .find(|t| t.name == name)
            .and_then(|t| t.annotations.as_ref()?.read_only_hint)
            .unwrap_or(false)
    };
    assert!(read_only("logcat") && read_only("screenshot") && !read_only("shell"));
}

#[tokio::test]
async fn status_forwards_once() {
    let fake = Fake::new(vec![("GET /v1/state", vec![ok(STATE)])]);
    let client = connect(&fake, scratch("forwards")).await;
    for _ in 0..2 {
        let params = CallToolRequestParams::new("status").with_arguments(serde_json::Map::new());
        let result = client.call_tool(params).await.unwrap();
        let data = result.structured_content.unwrap();
        assert_eq!(data["via"], "adb phone.test:5555");
        assert_eq!(data["guest"]["state"], "running");
        assert_eq!(data["opened"], false);
    }
    let forwards = fake.commands().iter().filter(|c| c.starts_with("forward tcp:0")).count();
    assert_eq!(forwards, 1);
    assert!(fake.requests().iter().all(|(to, _)| *to == Endpoint::Forward(41234)));
}

#[tokio::test]
async fn status_reuses_forward() {
    let list = b"other:5555 tcp:1111 localabstract:vnest-api\nphone.test:5555 tcp:2222 localabstract:vnest-api\n";
    let fake = Fake::with(
        vec![("GET /v1/state", vec![ok(STATE)])],
        vec![
            ("get-serialno", vec![Ok(SERIAL.to_vec())]),
            ("forward --list", vec![Ok(list.to_vec())]),
        ],
    );
    data(&fake, "status", json!({})).await;
    assert_eq!(fake.requests()[0].0, Endpoint::Forward(2222));
    assert!(!fake.commands().iter().any(|c| c.starts_with("forward tcp:0")));
}

#[tokio::test]
async fn status_reforwards_when_refused() {
    let fake =
        Fake::new(vec![("GET /v1/state", vec![Err(Error::Refused("gone".into())), ok(STATE)])]);
    data(&fake, "status", json!({})).await;
    assert_eq!(fake.requests().len(), 2);
    assert_eq!(fake.commands().iter().filter(|c| c.starts_with("forward tcp:0")).count(), 2);
}

#[tokio::test]
async fn status_passes_refusal() {
    let fake = Fake::new(vec![("GET /v1/state", vec![status(403, "the API is off")])]);
    let error = failure(&fake, "status", json!({"open": true})).await;
    assert!(error.contains("the API is off (HTTP 403)"), "{error}");
    assert!(!fake.commands().iter().any(|c| c.contains("am start")));
}

#[tokio::test]
async fn status_explains_silence() {
    let fake = Fake::new(vec![("GET /v1/state", vec![Err(Error::Transport("closed".into()))])]);
    let error = failure(&fake, "status", json!({})).await;
    assert!(error.contains("does not answer") && error.contains("open=true"), "{error}");
    assert!(!fake.commands().iter().any(|c| c.contains("am start")));
}

#[tokio::test]
async fn status_names_missing_app() {
    let fake = Fake::with(
        vec![("GET /v1/state", vec![Err(Error::Transport("closed".into()))])],
        vec![
            ("get-serialno", vec![Ok(SERIAL.to_vec())]),
            ("forward --list", vec![Ok(Vec::new())]),
            ("forward tcp:0", vec![Ok(b"41234".to_vec())]),
            ("pm path", vec![Err(Error::Adb("exit 1".into()))]),
        ],
    );
    let error = failure(&fake, "status", json!({})).await;
    assert!(error.contains("not installed"), "{error}");
}

#[tokio::test]
async fn status_opens_app() {
    let fake =
        Fake::new(vec![("GET /v1/state", vec![Err(Error::Transport("closed".into())), ok(STATE)])]);
    let data = data(&fake, "status", json!({"open": true})).await;
    assert_eq!(data["opened"], true);
    assert!(
        fake.commands()
            .iter()
            .any(|c| c == "shell am start -W -n com.vozeru.vnest/dev.dioxus.main.MainActivity")
    );
}

#[tokio::test]
async fn status_needs_adb() {
    let fake =
        Fake::with(Vec::new(), vec![("get-serialno", vec![Err(Error::Adb("no devices".into()))])]);
    let error = failure(&fake, "status", json!({})).await;
    assert!(error.contains("adb sees no phone"), "{error}");
}

#[tokio::test]
async fn guest_starts_and_waits() {
    let fake = Fake::new(vec![("POST /v1/start", vec![ok(STATE)])]);
    let data = data(&fake, "guest", json!({"action": "start"})).await;
    assert_eq!(data["state"], "running");
    assert_eq!(fake.targets(), ["POST /v1/start?wait=1&timeout=300"]);
    assert_eq!(fake.requests()[0].1.timeout, Duration::from_secs(315));
}

#[tokio::test]
async fn guest_stops_at_once() {
    let fake = Fake::new(vec![("POST /v1/stop", vec![ok(STATE)])]);
    data(&fake, "guest", json!({"action": "stop", "wait": false, "timeout": 99999})).await;
    assert_eq!(fake.targets(), ["POST /v1/stop?wait=0&timeout=600"]);
}

#[tokio::test]
async fn guest_reports_failure() {
    let fake = Fake::new(vec![(
        "POST /v1/start",
        vec![status(422, "the guest did not start: failed binder")],
    )]);
    let error = failure(&fake, "guest", json!({"action": "start"})).await;
    assert!(error.contains("failed binder (HTTP 422)"), "{error}");
}

#[tokio::test]
async fn guest_rejects_unknown_field() {
    let fake = Fake::new(Vec::new());
    let error = failure(&fake, "guest", json!({"action": "start", "wiat": true})).await;
    assert!(error.contains("unknown field"), "{error}");
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn shell_runs_sh() {
    let fake = Fake::new(vec![("POST /v1/run", vec![ran(3, "out")])]);
    let data =
        data(&fake, "shell", json!({"command": "getprop ro.product.model; exit 3", "stdin": "in"}))
            .await;
    assert_eq!(data["code"], 3);
    assert_eq!(data["stdout"], "out");
    let body = &fake.bodies()[0];
    assert_eq!(body["argv"], json!(["/system/bin/sh", "-c", "getprop ro.product.model; exit 3"]));
    assert_eq!(body["stdin"], "in");
    assert_eq!(body["timeout"], 60);
}

#[tokio::test]
async fn shell_runs_as_app() {
    let fake = Fake::new(vec![("POST /v2/guests/f2/run", vec![ran(0, "uid=10057")])]);
    data(&fake, "shell", json!({"guest": "f2", "command": "id", "user": "com.example"})).await;
    data(&fake, "shell", json!({"guest": "f2", "command": "id", "user": "10057"})).await;
    let bodies = fake.bodies();
    assert_eq!(bodies[0]["as"], "com.example");
    assert_eq!(bodies[1]["as"], 10057);
}

#[tokio::test]
async fn shell_clips_output() {
    let long = "x".repeat(100_005);
    let fake = Fake::new(vec![("POST /v1/run", vec![ran(0, &long)])]);
    let data = data(&fake, "shell", json!({"command": "yes"})).await;
    assert_eq!(data["stdout"].as_str().unwrap().len(), 100_000);
    assert_eq!(data["truncated"], true);
}

#[tokio::test]
async fn shell_rejects_empty() {
    let fake = Fake::new(Vec::new());
    failure(&fake, "shell", json!({"command": "  "})).await;
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn shell_needs_running_guest() {
    let fake = Fake::new(vec![(
        "POST /v1/run",
        vec![status(409, "the guest is stopped; start it first")],
    )]);
    let error = failure(&fake, "shell", json!({"command": "ls"})).await;
    assert!(error.contains("start it first"), "{error}");
}

fn png() -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    png.extend(720u32.to_be_bytes());
    png.extend(1280u32.to_be_bytes());
    png.extend(b"rest");
    png
}

#[tokio::test]
async fn screenshot_writes_png() {
    let shots = scratch("shot");
    let fake = Fake::new(vec![("GET /v1/screen", vec![Ok(Response { status: 200, body: png() })])]);
    let result = call_in(&fake, "screenshot", json!({}), shots.clone()).await;
    let data = result.structured_content.expect("structured");
    assert_eq!((data["width"].as_u64(), data["height"].as_u64()), (Some(720), Some(1280)));
    let path = PathBuf::from(data["path"].as_str().unwrap());
    assert!(path.starts_with(&shots));
    assert_eq!(std::fs::read(path).unwrap(), png());
}

#[tokio::test]
async fn screenshot_rejects_non_png() {
    let fake = Fake::new(vec![("GET /v1/screen", vec![ok("not a png")])]);
    let error = failure(&fake, "screenshot", json!({})).await;
    assert!(error.contains("not a PNG"), "{error}");
}

#[tokio::test]
async fn input_runs_steps() {
    let fake = Fake::new(vec![("POST /v1/run", vec![ran(0, "")])]);
    let steps = json!([
        {"tap": {"x": 360, "y": 640}},
        {"wait": 1},
        {"swipe": {"from": [100, 1000], "to": [100, 200]}},
        {"text": "hello world"},
        {"key": "back"},
    ]);
    let data = data(&fake, "input", json!({ "steps": steps })).await;
    assert_eq!(data["done"], 5);
    let argvs: Vec<Value> = fake.bodies().into_iter().map(|b| b["argv"].clone()).collect();
    assert_eq!(
        argvs,
        [
            json!(["/system/bin/input", "tap", "360", "640"]),
            json!(["/system/bin/input", "swipe", "100", "1000", "100", "200", "300"]),
            json!(["/system/bin/input", "text", "hello world"]),
            json!(["/system/bin/input", "keyevent", "KEYCODE_BACK"]),
        ]
    );
}

#[tokio::test]
async fn input_checks_all_first() {
    let fake = Fake::new(vec![("POST /v1/run", vec![ran(0, "")])]);
    let steps = json!([{"tap": {"x": 1, "y": 1}}, {"key": "BACK; reboot"}]);
    let error = failure(&fake, "input", json!({ "steps": steps })).await;
    assert!(error.contains("steps[1]"), "{error}");
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn input_stops_at_failure() {
    let fake =
        Fake::new(vec![("POST /v1/run", vec![ran(0, ""), ran(1, "Error: bad"), ran(0, "")])]);
    let steps =
        json!([{"tap": {"x": 1, "y": 1}}, {"tap": {"x": 2, "y": 2}}, {"tap": {"x": 3, "y": 3}}]);
    let error = failure(&fake, "input", json!({ "steps": steps })).await;
    assert!(error.contains("steps[1] failed after 1 done"), "{error}");
    assert_eq!(fake.requests().len(), 2);
}

#[tokio::test]
async fn install_reports_each() {
    let dir = scratch("install");
    let (good, bad) = (dir.join("good.apk"), dir.join("bad.apk"));
    std::fs::write(&good, b"good apk").unwrap();
    std::fs::write(&bad, b"bad apk").unwrap();
    let fake = Fake::new(vec![
        ("good apk", vec![ok(r#"{"output":"Success"}"#)]),
        (
            "bad apk",
            vec![Ok(Response {
                status: 422,
                body: br#"{"error":"Failure [INSTALL_FAILED_INVALID_APK]","code":1}"#.to_vec(),
            })],
        ),
    ]);
    let data = data(&fake, "install", json!({"paths": [bad, good]})).await;
    assert_eq!((data["installed"].as_u64(), data["failed"].as_u64()), (Some(1), Some(1)));
    assert!(data["results"][0]["error"].as_str().unwrap().contains("INSTALL_FAILED_INVALID_APK"));
    assert_eq!(data["results"][1]["output"], "Success");
    assert!(data["results"][1].get("error").is_none());
    assert_eq!(fake.targets(), ["POST /v1/install", "POST /v1/install"]);
}

#[tokio::test]
async fn install_checks_files_first() {
    let dir = scratch("install-missing");
    let good = dir.join("good.apk");
    std::fs::write(&good, b"apk").unwrap();
    let fake = Fake::new(Vec::new());
    let error = failure(
        &fake,
        "install",
        json!({"paths": [good, dir.join("gone.apk"), "relative.apk", "/x.txt"]}),
    )
    .await;
    assert!(
        error.contains("paths[1]") && error.contains("paths[2]") && error.contains("paths[3]"),
        "{error}"
    );
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn apps_lists_packages() {
    let fake = Fake::new(vec![("POST /v1/run", vec![ran(0, "package:org.b\npackage:com.a\n")])]);
    let data = data(&fake, "apps", json!({"action": "list"})).await;
    assert_eq!(data["packages"], json!(["com.a", "org.b"]));
    assert_eq!(fake.bodies()[0]["argv"], json!(["/system/bin/pm", "list", "packages", "-3"]));
}

#[tokio::test]
async fn apps_launches() {
    let fake = Fake::new(vec![("POST /v1/run", vec![ran(0, "Events injected: 1\n")])]);
    data(&fake, "apps", json!({"action": "launch", "package": "com.a"})).await;
    let argv = &fake.bodies()[0]["argv"];
    assert_eq!(argv[0], "/system/bin/monkey");
    assert_eq!(argv[2], "com.a");
}

#[tokio::test]
async fn apps_reports_launch_failure() {
    let fake = Fake::new(vec![(
        "POST /v1/run",
        vec![ran(0, "No activities found to run, monkey aborted.")],
    )]);
    let error = failure(&fake, "apps", json!({"action": "launch", "package": "com.a"})).await;
    assert!(error.contains("No activities"), "{error}");
}

#[tokio::test]
async fn apps_needs_confirm() {
    let fake = Fake::new(vec![("POST /v1/run", vec![ran(0, "Success")])]);
    let error = failure(&fake, "apps", json!({"action": "uninstall", "package": "com.a"})).await;
    assert!(error.contains("confirm=true"), "{error}");
    assert!(fake.requests().is_empty());
    let data =
        data(&fake, "apps", json!({"action": "clear", "package": "com.a", "confirm": true})).await;
    assert_eq!(data["done"], "com.a: Success");
    assert_eq!(fake.bodies()[0]["argv"], json!(["/system/bin/pm", "clear", "com.a"]));
}

#[tokio::test]
async fn apps_rejects_bad_package() {
    let fake = Fake::new(Vec::new());
    failure(&fake, "apps", json!({"action": "stop", "package": "com.a;reboot"})).await;
    failure(&fake, "apps", json!({"action": "stop"})).await;
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn logcat_filters_tags() {
    let fake = Fake::new(vec![("POST /v1/run", vec![ran(0, "one\ntwo\n")])]);
    let data = data(
        &fake,
        "logcat",
        json!({"lines": 50, "filters": ["ActivityManager:I"], "buffer": "crash"}),
    )
    .await;
    assert_eq!(data["lines"], json!(["one", "two"]));
    assert_eq!(
        fake.bodies()[0]["argv"],
        json!([
            "/system/bin/sh",
            "-c",
            TAIL,
            "sh",
            "50",
            "-d",
            "-v",
            "threadtime",
            "-b",
            "crash",
            "ActivityManager:I",
            "*:S"
        ])
    );
}

#[tokio::test]
async fn logcat_rejects_bad_filter() {
    let fake = Fake::new(Vec::new());
    let error = failure(&fake, "logcat", json!({"filters": ["-c"]})).await;
    assert!(error.contains("not Tag:Priority"), "{error}");
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn files_pulls() {
    let dir = scratch("pull");
    let local = dir.join("got.txt");
    let fake = Fake::new(vec![("GET /v1/file", vec![ok("contents")])]);
    let data = data(
        &fake,
        "files",
        json!({"action": "pull", "guest_path": "/sdcard/a b.txt", "local_path": local}),
    )
    .await;
    assert_eq!(data["bytes"], 8);
    assert_eq!(std::fs::read_to_string(&local).unwrap(), "contents");
    assert_eq!(fake.targets(), ["GET /v1/file?path=/sdcard/a%20b.txt"]);
    let error =
        failure(&fake, "files", json!({"action": "pull", "guest_path": "/x", "local_path": local}))
            .await;
    assert!(error.contains("overwrite=true"), "{error}");
}

#[tokio::test]
async fn files_pushes() {
    let dir = scratch("push");
    let local = dir.join("send.txt");
    std::fs::write(&local, "hello").unwrap();
    let fake = Fake::new(vec![
        ("POST /v1/run", vec![ran(1, "")]),
        ("PUT /v1/file", vec![ok(r#"{"path":"/sdcard/x","bytes":5}"#)]),
    ]);
    let data = data(
        &fake,
        "files",
        json!({"action": "push", "guest_path": "/sdcard/x", "local_path": local}),
    )
    .await;
    assert_eq!(data["bytes"], 5);
    assert_eq!(fake.targets(), ["POST /v1/run", "PUT /v1/file?path=/sdcard/x"]);
    assert_eq!(fake.requests()[1].1.body, b"hello");
}

#[tokio::test]
async fn files_keeps_guest_file() {
    let dir = scratch("push-kept");
    let local = dir.join("send.txt");
    std::fs::write(&local, "hello").unwrap();
    let fake = Fake::new(vec![("POST /v1/run", vec![ran(0, "")])]);
    let error = failure(
        &fake,
        "files",
        json!({"action": "push", "guest_path": "/sdcard/x", "local_path": local}),
    )
    .await;
    assert!(error.contains("there already in the guest"), "{error}");
    assert_eq!(fake.targets(), ["POST /v1/run"]);
}

#[tokio::test]
async fn files_rejects_relative() {
    let fake = Fake::new(Vec::new());
    failure(
        &fake,
        "files",
        json!({"action": "pull", "guest_path": "sdcard/x", "local_path": "/tmp/x"}),
    )
    .await;
    failure(
        &fake,
        "files",
        json!({"action": "pull", "guest_path": "/sdcard/x", "local_path": "x"}),
    )
    .await;
    assert!(fake.requests().is_empty());
}

async fn by_wifi(fake: &Fake, name: &'static str, args: Value) -> CallToolResult {
    let shots = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("vnest-mcp-shots");
    let client = connect_by(fake, shots, Way::Wifi("192.168.1.5:5558".into())).await;
    let params = CallToolRequestParams::new(name)
        .with_arguments(args.as_object().expect("object args").clone());
    client.call_tool(params).await.expect("tool call answers")
}

#[tokio::test]
async fn wifi_status_skips_adb() {
    let fake = Fake::with(vec![("GET /v1/state", vec![ok(STATE)])], Vec::new());
    let result = by_wifi(&fake, "status", json!({})).await;
    let data = result.structured_content.expect("structured");
    assert_eq!(data["via"], "wifi 192.168.1.5:5558");
    assert_eq!(fake.requests()[0].0, Endpoint::Wifi);
    assert!(fake.commands().is_empty());
}

#[tokio::test]
async fn wifi_sends_every_tool() {
    let fake = Fake::with(vec![("POST /v1/run", vec![ran(0, "1")])], Vec::new());
    let result = by_wifi(&fake, "shell", json!({"command": "getprop sys.boot_completed"})).await;
    assert_ne!(result.is_error, Some(true), "{}", text(&result));
    assert_eq!(fake.requests()[0].0, Endpoint::Wifi);
    assert!(fake.commands().is_empty());
}

#[tokio::test]
async fn wifi_does_not_reforward() {
    let fake =
        Fake::with(vec![("GET /v1/state", vec![Err(Error::Refused("no".into()))])], Vec::new());
    let result = by_wifi(&fake, "status", json!({})).await;
    assert_eq!(result.is_error, Some(true));
    assert!(text(&result).contains("phone's Wi-Fi"), "{}", text(&result));
    assert_eq!(fake.requests().len(), 1);
    assert!(fake.commands().is_empty());
}

#[tokio::test]
async fn wifi_cannot_open() {
    let fake = Fake::with(vec![("GET /v1/state", vec![ok(STATE)])], Vec::new());
    let result = by_wifi(&fake, "status", json!({"open": true})).await;
    assert_eq!(result.is_error, Some(true));
    assert!(text(&result).contains("open needs adb"), "{}", text(&result));
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn wifi_passes_wrong_token() {
    let fake = Fake::with(
        vec![("GET /v1/state", vec![status(401, "a wrong or missing token")])],
        Vec::new(),
    );
    let result = by_wifi(&fake, "status", json!({})).await;
    assert!(text(&result).contains("wrong or missing token (HTTP 401)"), "{}", text(&result));
}

#[tokio::test]
async fn wifi_names_unpaired() {
    let fake = Fake::with(vec![("GET /v1/state", vec![Err(Error::Unpaired)])], Vec::new());
    let result = by_wifi(&fake, "status", json!({})).await;
    let said = text(&result);
    assert!(said.contains("pair again") && !said.contains("phone's Wi-Fi"), "{said}");
}

fn guest_answer() -> Result<Response, Error> {
    ok(&GUEST.replace('\n', ""))
}

#[tokio::test]
async fn guests_lists_all() {
    let list = format!(r#"{{"guests":[{}]}}"#, GUEST.replace('\n', ""));
    let fake = Fake::new(vec![("GET /v2/guests", vec![ok(&list)])]);
    let data = data(&fake, "guests", json!({"action": "list"})).await;
    assert_eq!(data["guests"][0]["id"], "f2");
    assert_eq!(data["guests"][0]["switches"]["su"], true);
    assert_eq!(data["guests"][0]["identity"]["ro.serialno"], "ABC123");
    assert_eq!(data["guests"][0]["gsf_id"], "3912345678901234567");
    assert_eq!(fake.targets(), ["GET /v2/guests"]);
}

#[tokio::test]
async fn guests_lists_one() {
    let fake = Fake::new(vec![("GET /v2/guests/", vec![guest_answer()])]);
    let data = data(&fake, "guests", json!({"action": "list", "guest": "Second one"})).await;
    assert_eq!(data["guests"][0]["name"], "Second one");
    assert_eq!(fake.targets(), ["GET /v2/guests/Second%20one"]);
}

#[tokio::test]
async fn guests_creates_fork() {
    let fake = Fake::new(vec![("POST /v2/guests", vec![guest_answer()])]);
    let args = json!({"action": "create", "name": "Second one", "from": "f"});
    let data = data(&fake, "guests", args).await;
    assert_eq!(data["guests"][0]["id"], "f2");
    assert_eq!(fake.bodies(), [json!({"name": "Second one", "from": "f", "identity": "new"})]);
    let same = Fake::new(vec![("POST /v2/guests", vec![guest_answer()])]);
    let args = json!({"action": "create", "name": "x", "from": "f", "same_identity": true});
    self::data(&same, "guests", args).await;
    assert_eq!(same.bodies()[0]["identity"], "same");
    let error = failure(&fake, "guests", json!({"action": "create", "name": "x"})).await;
    assert!(error.contains("from is needed"), "{error}");
}

#[tokio::test]
async fn guests_passes_running_refusal() {
    let fake =
        Fake::new(vec![("POST /v2/guests", vec![status(409, "f is running: stop it first")])]);
    let args = json!({"action": "create", "name": "x", "from": "f"});
    let error = failure(&fake, "guests", args).await;
    assert!(error.contains("stop it first (HTTP 409)"), "{error}");
}

#[tokio::test]
async fn guests_changes() {
    let fake = Fake::new(vec![("PATCH /v2/guests/f2", vec![guest_answer()])]);
    let args =
        json!({"action": "change", "guest": "f2", "name": "Other", "switches": {"su": true}});
    data(&fake, "guests", args).await;
    assert_eq!(fake.bodies(), [json!({"name": "Other", "switches": {"su": true}})]);
    let error = failure(&fake, "guests", json!({"action": "change", "guest": "f2"})).await;
    assert!(error.contains("name or switches"), "{error}");
}

#[tokio::test]
async fn guests_deletes_with_confirm() {
    let fake = Fake::new(vec![("DELETE /v2/guests/f2", vec![ok(r#"{"removed":"f2"}"#)])]);
    let error = failure(&fake, "guests", json!({"action": "delete", "guest": "f2"})).await;
    assert!(error.contains("confirm=true"), "{error}");
    assert!(fake.requests().is_empty());
    let args = json!({"action": "delete", "guest": "f2", "confirm": true});
    let data = data(&fake, "guests", args).await;
    assert_eq!(data["removed"], "f2");
    assert_eq!(fake.targets(), ["DELETE /v2/guests/f2"]);
}

#[tokio::test]
async fn guests_shows_memory() {
    let memory = r#"{"free_mb":1800,"needed_mb":600,"fits":true,
        "guests":[{"id":"f","name":"Android 10","memory_mb":700}]}"#;
    let fake = Fake::new(vec![("GET /v2/memory", vec![ok(memory)])]);
    let data = data(&fake, "guests", json!({"action": "memory"})).await;
    assert_eq!(data["memory"]["fits"], true);
    assert_eq!(data["memory"]["guests"][0]["memory_mb"], 700);
}

#[tokio::test]
async fn tools_route_by_guest() {
    let dir = scratch("by-guest");
    let apk = dir.join("app.apk");
    std::fs::write(&apk, b"apk").unwrap();
    let pushed = dir.join("send.txt");
    std::fs::write(&pushed, "hello").unwrap();
    let state =
        r#"{"api":1,"app":"0.1.0","mode":"plain","guest":"f2","state":"running","why":null}"#;
    let fake = Fake::new(vec![
        ("GET /v2/guests/f2/state", vec![ok(state)]),
        ("POST /v2/guests/f2/start", vec![ok(state)]),
        ("POST /v2/guests/f2/stop", vec![ok(state)]),
        ("POST /v2/guests/f2/run", vec![ran(0, "package:com.example.app\n")]),
        ("GET /v2/guests/f2/screen", vec![Ok(Response { status: 200, body: png() })]),
        ("POST /v2/guests/f2/install", vec![ok(r#"{"output":"Success"}"#)]),
        ("GET /v2/guests/f2/file", vec![ok("contents")]),
        ("PUT /v2/guests/f2/file", vec![ok(r#"{"path":"/sdcard/x","bytes":5}"#)]),
    ]);
    let g = "f2";
    assert_eq!(data(&fake, "status", json!({"guest": g})).await["guest"]["guest"], "f2");
    data(&fake, "guest", json!({"guest": g, "action": "start"})).await;
    data(&fake, "guest", json!({"guest": g, "action": "stop", "wait": false})).await;
    data(&fake, "shell", json!({"guest": g, "command": "true"})).await;
    call_in(&fake, "screenshot", json!({"guest": g}), dir.clone()).await;
    data(&fake, "install", json!({"guest": g, "paths": [apk]})).await;
    data(&fake, "apps", json!({"guest": g, "action": "list"})).await;
    let got = dir.join("got");
    let pull = json!({"guest": g, "action": "pull", "guest_path": "/sdcard/a", "local_path": got});
    data(&fake, "files", pull).await;
    let push = json!({"guest": g, "action": "push", "guest_path": "/sdcard/x",
        "local_path": pushed, "overwrite": true});
    data(&fake, "files", push).await;
    let targets: Vec<String> =
        fake.targets().into_iter().map(|t| t.split('?').next().unwrap().to_owned()).collect();
    assert_eq!(
        targets,
        [
            "GET /v2/guests/f2/state",
            "POST /v2/guests/f2/start",
            "POST /v2/guests/f2/stop",
            "POST /v2/guests/f2/run",
            "GET /v2/guests/f2/screen",
            "POST /v2/guests/f2/install",
            "POST /v2/guests/f2/run",
            "GET /v2/guests/f2/file",
            "PUT /v2/guests/f2/file",
        ]
    );
}

#[tokio::test]
async fn logcat_asks_guest_route() {
    let fake = Fake::new(vec![("GET /v2/guests/f2/logcat", vec![ok("one\ntwo\n")])]);
    let args = json!({"guest": "f2", "lines": 2, "filters": ["ActivityManager:I", "*:E"],
        "buffer": "crash"});
    let data = data(&fake, "logcat", args).await;
    assert_eq!(data["lines"], json!(["one", "two"]));
    assert_eq!(
        fake.targets(),
        ["GET /v2/guests/f2/logcat?lines=2&filter=ActivityManager%3AI%20%2A%3AE&buffer=crash"]
    );
}

#[tokio::test]
async fn input_sends_app_steps() {
    let done = r#"{"done":[{"step":"1","tap":[1,2]},{"step":"2","pinch":"400 to 100"}]}"#;
    let fake = Fake::new(vec![("POST /v2/guests/f2/input", vec![ok(done)])]);
    let steps = json!([
        {"tap": {"x": 1, "y": 2}},
        {"key": "ctrl+a"},
        {"text": "héllo ✓"},
        {"long_press": {"x": 5, "y": 6}},
        {"gesture": {"fingers": [[[1, 1], [2, 2]], [[3, 3]]]}},
        {"pinch": {"x": 360, "y": 640}},
        {"rotate": {"x": 360, "y": 640, "degrees": 45.0}},
        {"tap_view": {"text": "OK"}},
        {"wait_view": {"find": {"id": "done"}, "gone": true}},
        {"launch": "com.example.app"},
        {"wait": 5},
    ]);
    let data = data(&fake, "input", json!({"guest": "f2", "steps": steps})).await;
    assert_eq!(data["done"], 2);
    assert_eq!(data["steps"][1]["pinch"], "400 to 100");
    assert_eq!(
        fake.bodies()[0]["steps"],
        json!([
            {"tap": [1, 2]},
            {"key": "ctrl+a"},
            {"text": "héllo ✓"},
            {"long": [5, 6]},
            {"gesture": [[[1, 1], [2, 2]], [[3, 3]]], "ms": 300},
            {"pinch": [360, 640], "ms": 300},
            {"rotate": [360, 640], "ms": 300, "degrees": 45.0},
            {"tap": {"text": "OK"}},
            {"wait": {"id": "done"}, "gone": true, "timeout": 10},
            {"launch": "com.example.app"},
            {"wait": 5},
        ])
    );
}

#[tokio::test]
async fn input_takes_first_guest_for_app_steps() {
    let fake = Fake::new(vec![("POST /v2/guests/f/input", vec![ok(r#"{"done":[{}]}"#)])]);
    data(&fake, "input", json!({"steps": [{"long_press": {"x": 1, "y": 1}}]})).await;
    assert_eq!(fake.targets(), ["POST /v2/guests/f/input"]);
}

#[tokio::test]
async fn input_checks_fingers() {
    let fake = Fake::new(vec![]);
    let eleven: Vec<Value> = (0..11).map(|_| json!([[1, 1]])).collect();
    let args = json!({"guest": "f", "steps": [{"gesture": {"fingers": eleven}}]});
    let error = failure(&fake, "input", args).await;
    assert!(error.contains("1 to 10 fingers"), "{error}");
    let args = json!({"guest": "f", "steps": [{"launch": "not;a package"}]});
    let error = failure(&fake, "input", args).await;
    assert!(error.contains("not a package name"), "{error}");
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn input_passes_step_failure() {
    let refusal = status(422, "step 1 (tap): no view fits {\"text\":\"OK\"}");
    let fake = Fake::new(vec![("POST /v2/guests/f/input", vec![refusal])]);
    let args = json!({"guest": "f", "steps": [{"tap_view": {"text": "OK"}}]});
    let error = failure(&fake, "input", args).await;
    assert!(error.contains("no view fits"), "{error}");
}

#[tokio::test]
async fn views_finds_and_cuts() {
    let view = |text: &str| {
        json!({"text": text, "id": "com.app:id/b", "desc": "", "class": "android.widget.Button",
            "package": "com.app", "bounds": [0, 0, 10, 10], "depth": 3, "checkable": false,
            "checked": false, "clickable": true, "enabled": true, "focusable": true,
            "focused": false, "scrollable": false, "long-clickable": false, "selected": false})
    };
    let answer = json!({"views": [view("a"), view("b"), view("c")]}).to_string();
    let fake = Fake::new(vec![("GET /v2/guests/f/views", vec![ok(&answer)])]);
    let args = json!({"find": {"clickable": true, "class": "Button"}, "max": 2});
    let data = data(&fake, "views", args).await;
    assert_eq!(data["total"], 3);
    assert_eq!(data["views"].as_array().unwrap().len(), 2);
    assert_eq!(data["views"][1]["text"], "b");
    assert_eq!(
        fake.targets(),
        ["GET /v2/guests/f/views?find=%7B%22class%22%3A%22Button%22%2C%22clickable%22%3Atrue%7D"]
    );
}

#[tokio::test]
async fn clipboard_reads_and_sets() {
    let fake = Fake::new(vec![
        ("GET /v2/guests/f2/clipboard", vec![ok(r#"{"text":"there"}"#)]),
        ("PUT /v2/guests/f2/clipboard", vec![ok(r#"{"text":"ü ✓"}"#)]),
    ]);
    let read = data(&fake, "clipboard", json!({"guest": "f2"})).await;
    assert_eq!(read["text"], "there");
    let set = data(&fake, "clipboard", json!({"guest": "f2", "text": "ü ✓"})).await;
    assert_eq!(set["text"], "ü ✓");
    assert_eq!(fake.bodies(), [json!({"text": "ü ✓"})]);
}

const MACRO: &str = r#"{"params":{"who":"Ann"},"steps":[{"tap":[1,2]},{"text":"{who}"}]}"#;

#[tokio::test]
async fn macros_list_and_get() {
    let fake = Fake::new(vec![
        ("GET /v2/guests/f/macros/log%20in", vec![ok(MACRO)]),
        (
            "GET /v2/guests/f/macros",
            vec![ok(
                r#"{"macros":[{"name":"log in","params":{"who":"Ann"},"steps":2}],"recording":null}"#,
            )],
        ),
    ]);
    let listed = data(&fake, "macros", json!({"action": "list"})).await;
    assert_eq!(listed["macros"][0]["name"], "log in");
    assert!(listed.get("recording").is_none());
    let one = data(&fake, "macros", json!({"action": "get", "name": "log in"})).await;
    assert_eq!(one["params"]["who"], "Ann");
    assert_eq!(one["steps"][1]["text"], "{who}");
}

#[tokio::test]
async fn macros_save_run_delete() {
    let fake = Fake::new(vec![
        ("PUT /v2/guests/f2/macros/hi", vec![ok(MACRO)]),
        ("POST /v2/guests/f2/macros/hi/run", vec![ok(r#"{"macro":"hi","done":[{"tap":[1,2]}]}"#)]),
        ("DELETE /v2/guests/f2/macros/hi", vec![ok(r#"{"removed":"hi"}"#)]),
    ]);
    let steps = json!([{"tap": [1, 2]}, {"if": {"text": "OK"}, "then": [{"key": "enter"}]}]);
    let args = json!({"guest": "f2", "action": "save", "name": "hi", "steps": steps, "params": {"who": "Ann"}});
    data(&fake, "macros", args).await;
    let ran = data(
        &fake,
        "macros",
        json!({"guest": "f2", "action": "run", "name": "hi", "params": {"who": "Bo"}}),
    )
    .await;
    assert_eq!(ran["steps"][0]["tap"], json!([1, 2]));
    let gone =
        data(&fake, "macros", json!({"guest": "f2", "action": "delete", "name": "hi"})).await;
    assert_eq!(gone["removed"], "hi");
    let bodies = fake.bodies();
    assert_eq!(bodies[0], json!({"steps": steps, "params": {"who": "Ann"}}));
    assert_eq!(bodies[1], json!({"params": {"who": "Bo"}}));
}

#[tokio::test]
async fn macros_record_and_stop() {
    let fake = Fake::new(vec![
        ("POST /v2/guests/f/recording", vec![ok(r#"{"recording":"walk"}"#)]),
        (
            "DELETE /v2/guests/f/recording",
            vec![ok(r#"{"name":"walk","params":{},"steps":[{"swipe":[1,2,3,4],"ms":300}]}"#)],
        ),
    ]);
    let started = data(&fake, "macros", json!({"action": "record", "name": "walk"})).await;
    assert_eq!(started["recording"], "walk");
    let kept = data(&fake, "macros", json!({"action": "stop"})).await;
    assert_eq!(kept["steps"][0]["swipe"], json!([1, 2, 3, 4]));
    assert_eq!(fake.bodies(), [json!({"name": "walk"})]);
}

#[tokio::test]
async fn macros_need_a_name() {
    let fake = Fake::new(Vec::new());
    let error = failure(&fake, "macros", json!({"action": "run"})).await;
    assert!(error.contains("name"), "{error}");
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn permissions_list_and_grant() {
    let fake = Fake::new(vec![
        (
            "GET /v2/guests/f/permissions?package=com.example",
            vec![ok(
                r#"{"package":"com.example","permissions":{"android.permission.CAMERA":false}}"#,
            )],
        ),
        (
            "POST /v2/guests/f/permissions",
            vec![ok(
                r#"{"package":"com.example","permission":"android.permission.CAMERA","granted":true}"#,
            )],
        ),
    ]);
    let listed = data(&fake, "permissions", json!({"package": "com.example"})).await;
    assert_eq!(listed["permissions"]["android.permission.CAMERA"], false);
    let args =
        json!({"package": "com.example", "permission": "android.permission.CAMERA", "grant": true});
    let granted = data(&fake, "permissions", args).await;
    assert_eq!(granted["permissions"]["android.permission.CAMERA"], true);
    assert_eq!(
        fake.bodies(),
        [
            json!({"package": "com.example", "permission": "android.permission.CAMERA", "grant": true})
        ]
    );
}

#[tokio::test]
async fn permissions_need_both() {
    let fake = Fake::new(Vec::new());
    failure(&fake, "permissions", json!({"package": "com.example", "grant": true})).await;
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn props_read_and_set() {
    let fake = Fake::new(vec![
        (
            "GET /v2/guests/f2/props?name=ro.product.model",
            vec![ok(r#"{"ro.product.model":"Pixel 4"}"#)],
        ),
        ("GET /v2/guests/f2/props", vec![ok(r#"{"a":"1","b":"2"}"#)]),
        ("PUT /v2/guests/f2/props", vec![ok(r#"{"debug.x":"1"}"#)]),
    ]);
    let one = data(&fake, "props", json!({"guest": "f2", "name": "ro.product.model"})).await;
    assert_eq!(one["props"]["ro.product.model"], "Pixel 4");
    let all = data(&fake, "props", json!({"guest": "f2"})).await;
    assert_eq!(all["props"]["b"], "2");
    let set = data(&fake, "props", json!({"guest": "f2", "set": {"debug.x": "1"}})).await;
    assert_eq!(set["props"]["debug.x"], "1");
    assert_eq!(fake.bodies(), [json!({"debug.x": "1"})]);
}

#[tokio::test]
async fn identity_reads_and_changes() {
    let identity = r#"{"phone":"Pixel 4","props":{"ro.product.model":"Pixel 4","nest.imei":"490154203237518"}}"#;
    let fake = Fake::new(vec![
        ("GET /v2/guests/f/identity", vec![ok(identity)]),
        (
            "PUT /v2/guests/f/identity",
            vec![ok(
                r#"{"phone":"Mine","props":{"ro.product.model":"X1"},"from":"the next start"}"#,
            )],
        ),
    ]);
    let read = data(&fake, "identity", json!({})).await;
    assert_eq!(read["props"]["nest.imei"], "490154203237518");
    let args = json!({"props": {"ro.product.model": "X1", "nest.imei": null}, "phone": "Mine", "renew": true});
    let changed = data(&fake, "identity", args).await;
    assert_eq!(changed["from"], "the next start");
    assert_eq!(
        fake.bodies(),
        [
            json!({"props": {"ro.product.model": "X1", "nest.imei": null}, "phone": "Mine", "renew": true})
        ]
    );
}

#[tokio::test]
async fn proxy_reads_sets_and_removes() {
    let url = "socks5://user:pass@203.0.113.7:1080";
    let fake = Fake::new(vec![
        ("GET /v2/guests/f2/proxy", vec![ok(r#"{"proxy":null}"#)]),
        (
            "PUT /v2/guests/f2/proxy",
            vec![
                ok(&format!(r#"{{"proxy":"{url}","from":"the next start"}}"#)),
                ok(r#"{"proxy":null,"from":"the next start"}"#),
            ],
        ),
    ]);
    let read = data(&fake, "proxy", json!({"guest": "f2"})).await;
    assert_eq!(read["proxy"], Value::Null);
    let set = data(&fake, "proxy", json!({"guest": "f2", "url": url})).await;
    assert_eq!(set["proxy"], url);
    let removed = data(&fake, "proxy", json!({"guest": "f2", "remove": true})).await;
    assert_eq!(removed["from"], "the next start");
    assert_eq!(fake.bodies(), [json!({"proxy": url}), json!({"proxy": null})]);
    let both = failure(&fake, "proxy", json!({"url": url, "remove": true})).await;
    assert!(both.contains("not both"), "{both}");
}

#[tokio::test]
async fn proxy_refusal_is_told() {
    let fake = Fake::new(vec![(
        "PUT /v2/guests/f/proxy",
        vec![status(400, "proxy: a proxy's URL starts with socks5:// or http://")],
    )]);
    let said = failure(&fake, "proxy", json!({"url": "ftp://x:1"})).await;
    assert!(said.contains("socks5://"), "{said}");
}

#[tokio::test]
async fn vpn_reads_sets_and_removes() {
    let config = "[Interface]\nPrivateKey = a\nAddress = 10.2.0.2/32\n[Peer]\nPublicKey = b\nEndpoint = vpn.test:51820\nAllowedIPs = 0.0.0.0/0\n";
    let fake = Fake::new(vec![
        ("GET /v2/guests/f/vpn", vec![ok(r#"{"wireguard":null}"#)]),
        (
            "PUT /v2/guests/f/vpn",
            vec![
                ok(&json!({"wireguard": config, "from": "the next start"}).to_string()),
                status(409, "wireguard: the guest has a proxy: take it away first"),
            ],
        ),
    ]);
    let read = data(&fake, "vpn", json!({})).await;
    assert_eq!(read["wireguard"], Value::Null);
    let set = data(&fake, "vpn", json!({"wireguard": config})).await;
    assert_eq!(set["wireguard"], config);
    let refused = failure(&fake, "vpn", json!({"remove": true})).await;
    assert!(refused.contains("has a proxy"), "{refused}");
    assert_eq!(fake.bodies(), [json!({"wireguard": config}), json!({"wireguard": null})]);
    let both = failure(&fake, "vpn", json!({"wireguard": config, "remove": true})).await;
    assert!(both.contains("not both"), "{both}");
}

#[tokio::test]
async fn network_reads_and_clears() {
    let record = r#"{"seq":7,"time":1,"pid":2,"uid":10057,"app":"com.example","kind":"connect","protocol":"tcp","address":"1.2.3.4","port":443,"result":0,"error":null}"#;
    let fake = Fake::new(vec![
        (
            "GET /v2/guests/f2/net?since=6&wait=60&max=1000",
            vec![ok(&format!(r#"{{"next":7,"records":[{record}],"on":true}}"#))],
        ),
        ("DELETE /v2/guests/f2/net", vec![ok(r#"{"cleared":true}"#)]),
    ]);
    let args = json!({"guest": "f2", "action": "read", "since": 6, "wait": 90, "max": 5000});
    let read = data(&fake, "network", args).await;
    assert_eq!(read["next"], 7);
    assert_eq!(read["records"][0]["app"], "com.example");
    let cleared = data(&fake, "network", json!({"guest": "f2", "action": "clear"})).await;
    assert_eq!(cleared["cleared"], true);
}

#[tokio::test]
async fn network_writes_pcap() {
    let shots = scratch("pcap");
    let pcap = b"\xd4\xc3\xb2\xa1rest";
    let fake = Fake::new(vec![(
        "GET /v2/guests/f/net.pcap",
        vec![Ok(Response { status: 200, body: pcap.to_vec() })],
    )]);
    let result = call_in(&fake, "network", json!({"action": "pcap"}), shots.clone()).await;
    let data = result.structured_content.expect("structured content");
    let path = data["path"].as_str().unwrap();
    assert!(path.starts_with(shots.to_str().unwrap()) && path.ends_with(".pcap"), "{path}");
    assert_eq!(std::fs::read(path).unwrap(), pcap);
    assert_eq!(data["bytes"], 8);
}
