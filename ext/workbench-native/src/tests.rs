use crate::{
    process::{Cancellation, Cli, Invocation, MockAgent, RoleConfig},
    project::git,
    repo,
    state::{State, field, id},
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

mod attachments;
mod execution;
mod handoff;
mod storage;

const PHONE: crate::remote_storage::Device<'static> = crate::remote_storage::Device {
    id: "phone",
    public_key: "confirmed-key",
};
fn confirm_test_devices(st: &State) -> Result<()> {
    st.read(|db| {
        Ok(db.execute_batch(
            "INSERT INTO remote_devices(id,name,public_key,created_at,last_seen_at) VALUES
        ('phone','Phone','confirmed-key',1,1),('other','Other','other-key',2,2)",
        )?)
    })
}

fn mock_state(dir: &Path, agent: MockAgent) -> Result<Arc<State>> {
    let mut state = State::open(dir)?;
    let runner = &mut Arc::get_mut(&mut state)
        .expect("fresh state is unique")
        .agent;
    runner.mock = Some(agent);
    runner.mock_models = Some(json!([{
        "model":"fixture-worker","displayName":"Worker","hidden":false,"isDefault":true,
        "defaultReasoningEffort":"low","inputModalities":["text","image"],
        "supportedReasoningEfforts":[{"reasoningEffort":"low","description":"Low"}]
    }]));
    runner.review_mock = Some(Box::new(|_, _, _| {
        Ok(json!({
            "verdict": "correct",
            "justification": "审查完成",
            "findings": []
        })
        .to_string())
    }));
    Ok(state)
}
fn until(mut check: impl FnMut() -> Result<bool>) -> Result<()> {
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        if check()? {
            return Ok(());
        }
        if Instant::now() > end {
            bail!("state transition timed out")
        }
        thread::sleep(Duration::from_millis(20))
    }
}
fn spec(key: &str) -> Value {
    json!({"key":key,"title":key,"delivery":key,"dependsOn":[],"paths":[]})
}

fn decision(intent: &str, tasks: Value) -> Value {
    json!({"intent":intent,"fullTest":matches!(intent,"plan" | "execute"),"reviewTests":false,
        "message":"已记录","title":"仓库讨论","tasks":tasks,"boardPosts":[],
        "question":if intent=="clarify"{json!({"mode":"single","prompt":"选择目标","options":["甲","乙"],"recommendedIndex":null,"recommendation":null})}else{Value::Null}})
}

fn mixed_agents() -> Value {
    json!({"lead":{"provider":"antigravity","model":null,"effort":null},
           "worker":{"provider":"codex","model":"fixture-worker","effort":"low"}})
}

fn check_role(config: &RoleConfig, lead: bool) -> Result<()> {
    let expected = if lead {
        (Cli::Antigravity, None, None)
    } else {
        (Cli::Codex, Some("fixture-worker"), Some("low"))
    };
    anyhow::ensure!(
        (
            config.cli,
            config.model.as_deref(),
            config.effort.as_deref()
        ) == expected,
        "wrong role {config:?}"
    );
    Ok(())
}

struct Repository {
    _tmp: TempDir,
    st: Arc<State>,
    root: String,
    s: String,
    answers: Arc<Mutex<Vec<Value>>>,
    release: Arc<AtomicBool>,
}
impl Repository {
    fn new() -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("source");
        fs::create_dir(&root)?;
        git(&root, &["init", "-b", "main"])?;
        git(&root, &["config", "user.useConfigOnly", "true"])?;
        git(&root, &["config", "user.name", ""])?;
        git(&root, &["config", "user.email", ""])?;
        git(
            &root,
            &["config", "workbench.verify", "git diff --quiet HEAD"],
        )?;
        fs::write(root.join("base"), "base")?;
        git(&root, &["add", "."])?;
        git(&root, &["commit", "-m", "base"])?;
        let answers = Arc::new(Mutex::new(Vec::<Value>::new()));
        let release = Arc::new(AtomicBool::new(false));
        let agent = {
            let answers = answers.clone();
            let release = release.clone();
            Box::new(
                move |config: &RoleConfig,
                      a: &Invocation,
                      cancel: &Cancellation|
                      -> Result<String> {
                    check_role(config, a.schema.is_some())?;
                    if a.schema.is_some_and(|s| s.contains("\"remove\"")) {
                        return Ok(json!({"remove":[]}).to_string());
                    }
                    if a.schema.is_some_and(|s| s.contains("\"approved\"")) {
                        return Ok(json!({"approved":true,"reason":""}).to_string());
                    }
                    if a.schema
                        .is_some_and(|s| s.contains("\"reason\"") || s.contains("\"downstream\""))
                    {
                        return Ok(json!({"action":"blocked","reason":"缺少验证前置条件"}).to_string());
                    }
                    if a.schema.is_some() {
                        return Ok(answers
                            .lock()
                            .expect("answers lock poisoned")
                            .pop()
                            .context("missing coordinator answer")?
                            .to_string());
                    }
                    while !release.load(Ordering::Acquire) {
                        if cancel.is_cancelled() {
                            bail!("stopped")
                        }
                        thread::sleep(Duration::from_millis(2));
                    }
                    let task: Value =
                        serde_json::from_str(a.prompt.lines().last().context("missing task")?)?;
                    let filename = task["paths"]
                        .get(0)
                        .and_then(Value::as_str)
                        .unwrap_or(field(&task, "key")?);
                    fs::write(a.dir.join(filename), field(&task, "title")?)?;
                    Ok("完成\n---COMMIT---\n更新任务文件".into())
                },
            )
        };
        let st = mock_state(&tmp.path().join("state"), agent)?;
        let opened = repo::request(&st, "/open", &json!({"path":root}))?;
        Ok(Self {
            _tmp: tmp,
            st,
            root: field(&opened["repo"], "root")?.into(),
            s: String::new(),
            answers,
            release,
        })
    }
    fn snap(&self) -> Result<Value> {
        repo::snapshot(&self.st, &self.root)
    }
    fn action(&self, action: &str, task: Option<&str>) -> Result<Value> {
        if action == "discuss" {
            return self.say("执行任务并运行全量测试");
        }
        let body = json!({"root":self.root,"requirement":self.s,"action":action,"task":task,"text":"测试","id":id()});
        repo::request(&self.st, "/coordinator", &body)
    }
    fn discuss(&mut self, d: Value) -> Result<()> {
        let text = if d["fullTest"] == true {
            "执行任务并运行全量测试"
        } else {
            "测试"
        };
        self.answers.lock().expect("answers lock poisoned").push(d);
        self.s = field(&self.say(text)?, "requirement")?.to_owned();
        let finished = until(|| Ok(!self.st.is_busy(&self.s, "analysis")));
        let snap = self.snap()?;
        let current = snap["requirements"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == self.s)
            .context("analyzed session missing")?;
        finished.with_context(|| {
            format!(
                "waiting for analysis in {}: actual {}, error={}",
                self.s, current["state"], current["error"]
            )
        })?;
        anyhow::ensure!(current["error"].is_null(), "{}", current["error"]);
        Ok(())
    }
    fn say(&self, text: &str) -> Result<Value> {
        let mut body =
            json!({"root":self.root,"requirement":self.s,"action":"discuss","text":text,"id":id()});
        if self.s.is_empty() {
            body["agents"] = mixed_agents();
        }
        repo::request(&self.st, "/coordinator", &body)
    }
    fn wait_state(&self, state: &str) -> Result<Value> {
        let idle = self.st.drain_timeout(&self.s, Duration::from_secs(120));
        let snap = self.snap()?;
        let req = snap["requirements"]
            .as_array()
            .expect("requirements list")
            .iter()
            .find(|r| r["id"] == self.s)
            .with_context(|| format!("missing requirement {}", self.s))?;
        if !idle || req["state"] != state {
            let last = snap["timeline"]
                .as_array()
                .unwrap()
                .iter()
                .rev()
                .find(|row| row["requirement"] == self.s);
            bail!(
                "waiting for {state} in {}: actual {}, idle={idle}, error={}, last event={}, tasks={}",
                self.s,
                req["state"],
                req["error"],
                last.map_or(&Value::Null, |row| &row["event"]),
                snap["tasks"]
            );
        }
        Ok(snap)
    }
}

fn init_git_repo(dir: &Path, verify_cmd: &str) -> Result<String> {
    fs::create_dir_all(dir)?;
    git(dir, &["init", "-b", "main"])?;
    git(dir, &["config", "core.autocrlf", "false"])?;
    git(dir, &["config", "workbench.verify", verify_cmd])?;
    fs::write(dir.join("lib.txt"), "line1\nline2\nline3\nline4\nline5\n")?;
    git(dir, &["add", "."])?;
    git(dir, &["commit", "-m", "initial"])?;
    git(dir, &["rev-parse", "--show-toplevel"])
}
