use super::{Decision, Intent, ReviewRepair};
use crate::{
    prompts::{CoordinatorPrompt, CoordinatorScene},
    repo::schema,
};
use anyhow::{Result, ensure};
use schemars::JsonSchema;
use serde::ser::{Serialize, SerializeMap, Serializer};
use serde_json::{Map, Value, json};

pub(crate) const PROTOCOL_VERSION: i64 = 7;

const TOP_LEVEL_FIELD_PRIORITY: &[&str] = &["intent", "title", "message"];

fn ordered_top_level_keys(properties: &Map<String, Value>) -> Vec<String> {
    let mut keys = Vec::with_capacity(properties.len());
    for &name in TOP_LEVEL_FIELD_PRIORITY {
        if properties.contains_key(name) {
            keys.push(name.to_owned());
        }
    }
    for key in properties.keys() {
        if !TOP_LEVEL_FIELD_PRIORITY.contains(&key.as_str()) {
            keys.push(key.clone());
        }
    }
    keys
}

struct OrderedProperties<'a>(&'a Map<String, Value>);

impl Serialize for OrderedProperties<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for &name in TOP_LEVEL_FIELD_PRIORITY {
            if let Some(value) = self.0.get(name) {
                map.serialize_entry(name, value)?;
            }
        }
        for (key, value) in self.0 {
            if !TOP_LEVEL_FIELD_PRIORITY.contains(&key.as_str()) {
                map.serialize_entry(key, value)?;
            }
        }
        map.end()
    }
}

struct OrderedDecisionSchema<'a>(&'a Map<String, Value>);

impl Serialize for OrderedDecisionSchema<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (key, value) in self.0 {
            if key == "properties"
                && let Some(props) = value.as_object()
            {
                map.serialize_entry(key, &OrderedProperties(props))?;
            } else {
                map.serialize_entry(key, value)?;
            }
        }
        map.end()
    }
}

pub(super) struct DecisionProtocol {
    pub(super) schema: String,
    validator: jsonschema::Validator,
    route_by_id: bool,
    allows_tasks: bool,
}

fn compact_schema<T: JsonSchema>() -> Result<Value> {
    fn compact(node: &mut Value) {
        match node {
            Value::Object(map) => {
                map.remove("description");
                map.remove("default");
                map.values_mut().for_each(compact);
            }
            Value::Array(items) => items.iter_mut().for_each(compact),
            _ => {}
        }
    }
    let mut document: Value = serde_json::from_str(&schema::<T>()?)?;
    let root = document.as_object_mut().unwrap();
    root.remove("$schema");
    root.remove("title");
    compact(&mut document);
    Ok(document)
}

fn omit(object: &mut Value, fields: &[&str]) {
    let properties = object["properties"].as_object_mut().unwrap();
    properties.retain(|key, _| !fields.contains(&key.as_str()));
    object["required"] = json!(properties.keys().collect::<Vec<_>>());
}

impl DecisionProtocol {
    pub(super) fn new(input: &CoordinatorPrompt<'_>) -> Result<Self> {
        use CoordinatorScene::*;
        let scene = input.scene();
        let mut doc = compact_schema::<Decision>()?;
        doc["$defs"]["Intent"]["enum"] = match scene {
            Discussion => json!(["reply", "clarify"]),
            TargetTask => json!(["reply", "clarify", "execute", "intervene"]),
            CandidateDelivery => json!(["reply", "clarify", "merge"]),
            Grill | PlanFromDiscussion => json!(["reply", "clarify", "plan"]),
            ReviewFindings | Planning | BoardEscalation => {
                json!(["reply", "clarify", "plan", "execute"])
            }
            Full => json!(["reply", "clarify", "plan", "execute", "merge"]),
        };
        let tasks = input.routable_tasks(scene);
        let route_by_id = !tasks.is_empty();
        if route_by_id {
            let intents = doc["$defs"]["Intent"]["enum"].as_array_mut().unwrap();
            intents.extend([json!("intervene"), json!("supplement")]);
            if scene != BoardEscalation {
                intents.push(json!("clarifyTarget"));
            }
            let mut ids = vec![Value::Null];
            ids.extend(
                tasks
                    .iter()
                    .filter_map(|task| task["id"].as_str().map(Value::from)),
            );
            doc["properties"]["targetTaskId"]["enum"] = Value::Array(ids);
        } else {
            omit(&mut doc, &["targetTaskId"]);
        }
        if scene == Grill {
            doc["properties"]["discussion"] = json!({"$ref":"#/$defs/Discussion"});
        } else {
            omit(&mut doc, &["discussion"]);
            let defs = doc["$defs"].as_object_mut().unwrap();
            defs.remove("Discussion");
            defs.remove("DiscussionStatus");
        }
        if scene.allows_verification() {
            doc["properties"]["fullTest"] = json!({"type":"boolean"});
            doc["properties"]["reviewTests"] = json!({"type":"boolean"});
        } else {
            omit(&mut doc, &["fullTest", "reviewTests"]);
        }
        let allows_tasks = scene.allows_tasks();
        if !allows_tasks {
            omit(&mut doc, &["tasks", "cancelTasks", "fanOut"]);
            let defs = doc["$defs"].as_object_mut().unwrap();
            defs.remove("TaskSpec");
            defs.remove("TaskWorkspace");
            defs.remove("FanOutGroup");
            defs.remove("FanOutItem");
        } else {
            if !input.has_history() {
                omit(&mut doc, &["cancelTasks"]);
                omit(
                    &mut doc["$defs"]["TaskSpec"],
                    &["reuseAttempt", "reusePaths"],
                );
            }
            if input.task_skills(scene).is_empty() {
                omit(&mut doc["$defs"]["TaskSpec"], &["skills"]);
                omit(&mut doc["$defs"]["FanOutGroup"], &["skills"]);
            }
        }
        if !scene.allows_board_posts() {
            omit(&mut doc, &["boardPosts"]);
            let defs = doc["$defs"].as_object_mut().unwrap();
            defs.remove("DecisionBoardPost");
            defs.remove("DecisionBoardPostKind");
        }
        let root = doc.as_object_mut().unwrap();
        let required = ordered_top_level_keys(root["properties"].as_object().unwrap());
        root.insert("required".into(), json!(required));
        let schema = serde_json::to_string(&OrderedDecisionSchema(doc.as_object().unwrap()))?;
        Ok(Self {
            schema,
            validator: jsonschema::validator_for(&doc)?,
            route_by_id,
            allows_tasks,
        })
    }

    pub(super) fn parse(&self, answer: &str) -> Result<Decision> {
        let mut value: Value = serde_json::from_str(answer)?;
        // Older decisions do not include the nullable routing field.
        if self.route_by_id
            && let Some(object) = value.as_object_mut()
        {
            object.entry("targetTaskId").or_insert(Value::Null);
        }
        // Older decisions may omit fanOut, task workspace, or task forkFrom; fill defaults before validation.
        if self.allows_tasks {
            if let Some(object) = value.as_object_mut() {
                object.entry("fanOut").or_insert_with(|| json!([]));
            }
            if let Some(tasks) = value.get_mut("tasks").and_then(Value::as_array_mut) {
                for task in tasks {
                    if let Some(object) = task.as_object_mut() {
                        object
                            .entry("workspace")
                            .or_insert_with(|| json!("worktree"));
                        object.entry("forkFrom").or_insert(Value::Null);
                    }
                }
            }
        }
        self.validator.validate(&value).map_err(|error| {
            anyhow::anyhow!(
                "Decision JSON Schema {}: {}",
                error.instance_path(),
                error.masked()
            )
        })?;
        // Only fill fields excluded by this scene, after validating the wire object.
        let object = value.as_object_mut().unwrap();
        object.entry("cancelTasks").or_insert_with(|| json!([]));
        object.entry("boardPosts").or_insert_with(|| json!([]));
        object.entry("fanOut").or_insert_with(|| json!([]));
        let tasks = object.entry("tasks").or_insert_with(|| json!([]));
        for task in tasks.as_array_mut().unwrap() {
            task.as_object_mut()
                .unwrap()
                .entry("reusePaths")
                .or_insert_with(|| json!([]));
        }
        let decision: Decision = serde_json::from_value(value)?;
        if self.route_by_id && matches!(decision.intent, Intent::Intervene | Intent::Supplement) {
            ensure!(decision.target_task_id.is_some(), "缺少目标任务 ID");
        }
        decision.validate_payload()?;
        Ok(decision)
    }
}

pub(super) fn review_repair_schema() -> Result<String> {
    Ok(compact_schema::<ReviewRepair>()?.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompts::CoordinatorMode;

    fn input(context: &Value) -> CoordinatorPrompt<'_> {
        CoordinatorPrompt {
            mode: CoordinatorMode::Normal,
            grill_active: false,
            session_task_skills: &[],
            skills: &[],
            handoff_section: "",
            context,
        }
    }

    #[test]
    fn task_workspace_schema_legacy_fallback_and_readonly_reuse_validation() -> Result<()> {
        use crate::repo::{TaskSpec, TaskWorkspace};

        assert_eq!(PROTOCOL_VERSION, 7);

        let planning = DecisionProtocol::new(&input(&json!({"tasks":[]})))?;
        let schema: Value = serde_json::from_str(&planning.schema)?;
        assert_eq!(
            schema["$defs"]["TaskWorkspace"],
            json!({"type":"string","enum":["readonly","direct","worktree"]})
        );
        assert_eq!(
            schema["$defs"]["TaskSpec"]["properties"]["workspace"],
            json!({"$ref":"#/$defs/TaskWorkspace"})
        );
        assert!(
            schema["$defs"]["TaskSpec"]["properties"]
                .get("handoff")
                .is_none(),
            "TaskSpec must not expose removed handoff field"
        );
        assert!(
            schema["$defs"]["TaskSpec"]["required"]
                .as_array()
                .unwrap()
                .contains(&json!("workspace"))
        );

        let targeted_schema: Value = serde_json::from_str(
            &DecisionProtocol::new(&input(&json!({"targetTask":{"id":"a"}})))?.schema,
        )?;
        assert!(targeted_schema["$defs"].get("TaskSpec").is_none());
        assert!(targeted_schema["$defs"].get("TaskWorkspace").is_none());
        assert!(targeted_schema["$defs"].get("DecisionBoardPost").is_none());

        // Explicit modes and legacy omission default to worktree.
        let decision = json!({
            "intent":"execute","title":"混用任务","message":"已拆分为只读、直改和隔离任务",
            "question":null,"fullTest":false,"reviewTests":false,"boardPosts":[],
            "tasks":[
                {"key":"audit","title":"调研","delivery":"只读排查","dependsOn":[],"paths":["src/a.rs"],"workspace":"readonly"},
                {"key":"patch","title":"直改","delivery":"主目录修改","dependsOn":["audit"],"paths":["src/a.rs"],"workspace":"direct"},
                {"key":"iso","title":"隔离","delivery":"隔离实现","dependsOn":["audit"],"paths":["src/b.rs"],"workspace":"worktree"},
                {"key":"legacy","title":"旧格式","delivery":"兼容缺省","dependsOn":[],"paths":[]}
            ]
        });
        let parsed = planning.parse(&decision.to_string())?;
        let modes: Vec<_> = parsed.tasks.iter().map(|t| t.workspace).collect();
        assert_eq!(
            modes,
            vec![
                TaskWorkspace::Readonly,
                TaskWorkspace::Direct,
                TaskWorkspace::Worktree,
                TaskWorkspace::Worktree
            ]
        );
        assert_eq!(
            serde_json::to_value(&parsed.tasks[0])?["workspace"],
            json!("readonly")
        );
        assert_eq!(
            serde_json::to_value(&parsed.tasks[1])?["workspace"],
            json!("direct")
        );
        assert_eq!(
            serde_json::to_value(&parsed.tasks[3])?["workspace"],
            json!("worktree")
        );

        // Legacy TaskSpec.handoff is strictly rejected by both JSON Schema and serde.
        let mut with_handoff = decision.clone();
        with_handoff["tasks"][0]["handoff"] = json!("legacy");
        assert!(planning.parse(&with_handoff.to_string()).is_err());
        assert!(
            serde_json::from_value::<TaskSpec>(json!({
                "key":"old","title":"旧任务","delivery":"兼容","dependsOn":[],"paths":[],
                "reusePaths":[],"reuseAttempt":null,"handoff":""
            }))
            .is_err()
        );

        // Direct TaskSpec deserialization without handoff defaults missing workspace to worktree.
        let legacy_spec: TaskSpec = serde_json::from_value(json!({
            "key":"old","title":"旧任务","delivery":"兼容","dependsOn":[],"paths":[],"reusePaths":[],"reuseAttempt":null
        }))?;
        assert_eq!(legacy_spec.workspace, TaskWorkspace::Worktree);

        // Invalid or null workspace is rejected by JSON Schema.
        for bad in [json!("sandbox"), Value::Null, json!(1)] {
            let mut invalid = decision.clone();
            invalid["tasks"][0]["workspace"] = bad;
            assert!(planning.parse(&invalid.to_string()).is_err());
        }

        // Non-worktree tasks (readonly / direct) with non-empty reusePaths are rejected; empty reusePaths and worktree reusePaths succeed.
        let with_history = DecisionProtocol::new(&input(&json!({"tasks":[{"id":"t1"}]})))?;
        let mut history_decision = json!({
            "intent":"execute","title":"返修","message":"检查复用路径",
            "question":null,"targetTaskId":null,"fullTest":false,"reviewTests":false,"cancelTasks":[],"boardPosts":[],
            "tasks":[{
                "key":"audit","title":"调研","delivery":"只读排查","dependsOn":[],
                "paths":["src/a.rs"],"reusePaths":["src/a.rs"],"reuseAttempt":"a1",
                "workspace":"readonly"
            }]
        });
        let err = with_history
            .parse(&history_decision.to_string())
            .unwrap_err();
        assert!(err.to_string().contains("仅隔离工作区任务支持 reusePaths"));

        history_decision["tasks"][0]["reusePaths"] = json!([]);
        with_history.parse(&history_decision.to_string())?;

        history_decision["tasks"][0]["reusePaths"] = json!(["src/a.rs"]);
        history_decision["tasks"][0]["workspace"] = json!("direct");
        let err = with_history
            .parse(&history_decision.to_string())
            .unwrap_err();
        assert!(err.to_string().contains("仅隔离工作区任务支持 reusePaths"));

        history_decision["tasks"][0]["reusePaths"] = json!([]);
        with_history.parse(&history_decision.to_string())?;

        history_decision["tasks"][0]["reusePaths"] = json!(["src/a.rs"]);
        history_decision["tasks"][0]["workspace"] = json!("worktree");
        with_history.parse(&history_decision.to_string())?;
        Ok(())
    }

    #[test]
    fn fork_from_and_fan_out_schema_protocol_v7_and_legacy_compat() -> Result<()> {
        use crate::repo::{TaskSpec, TaskWorkspace};

        assert_eq!(PROTOCOL_VERSION, 7);

        let planning = DecisionProtocol::new(&input(&json!({"tasks":[]})))?;
        let schema: Value = serde_json::from_str(&planning.schema)?;
        assert!(
            schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("fanOut"))
        );
        assert!(
            schema["$defs"]["TaskSpec"]["required"]
                .as_array()
                .unwrap()
                .contains(&json!("forkFrom"))
        );
        assert!(schema["$defs"].get("FanOutGroup").is_some());
        assert!(schema["$defs"].get("FanOutItem").is_some());
        assert!(
            schema["$defs"]["FanOutGroup"]["properties"]
                .get("skills")
                .is_none(),
            "FanOutGroup.skills should be omitted when no session task skills are active"
        );

        let with_skills_ctx = json!({"tasks":[]});
        let with_skills = DecisionProtocol::new(&CoordinatorPrompt {
            mode: CoordinatorMode::Normal,
            grill_active: false,
            session_task_skills: &["simplify".to_owned()],
            skills: &[],
            handoff_section: "",
            context: &with_skills_ctx,
        })?;
        let skills_schema: Value = serde_json::from_str(&with_skills.schema)?;
        assert!(
            skills_schema["$defs"]["FanOutGroup"]["properties"]
                .get("skills")
                .is_some()
        );

        // Non-task scenes omit fanOut and its definitions.
        let targeted_schema: Value = serde_json::from_str(
            &DecisionProtocol::new(&input(&json!({"targetTask":{"id":"a"}})))?.schema,
        )?;
        assert!(targeted_schema["properties"].get("fanOut").is_none());
        assert!(targeted_schema["$defs"].get("FanOutGroup").is_none());
        assert!(targeted_schema["$defs"].get("FanOutItem").is_none());

        // Valid v7 Decision with forkFrom + fanOut.
        let v7_decision = json!({
            "intent": "execute",
            "title": "分片扇出与热派生",
            "message": "先调研再按分片并行实现",
            "question": null,
            "fullTest": false,
            "reviewTests": false,
            "tasks": [{
                "key": "audit",
                "title": "只读调研",
                "delivery": "排查模块边界",
                "dependsOn": [],
                "paths": ["src/lib.rs"],
                "forkFrom": "coordinator",
                "workspace": "readonly"
            }],
            "fanOut": [{
                "keyPrefix": "impl",
                "titlePrefix": "实现分片",
                "deliveryTemplate": "完成 {target} 的改动，路径 {paths}",
                "items": [
                    {"key": "a", "target": "模块 A", "paths": ["src/a.rs"], "note": null},
                    {"key": null, "target": "模块 B", "paths": ["src/b.rs"], "note": "保持兼容"}
                ],
                "workspace": "worktree",
                "dependsOn": ["audit"],
                "forkFrom": "audit",
                "sharedPaths": ["src/shared.rs"]
            }],
            "boardPosts": []
        });
        let parsed = planning.parse(&v7_decision.to_string())?;
        assert_eq!(parsed.tasks.len(), 1);
        assert_eq!(parsed.tasks[0].fork_from.as_deref(), Some("coordinator"));
        assert_eq!(parsed.fan_out.len(), 1);
        let expanded = parsed.expanded_tasks()?;
        assert_eq!(expanded.len(), 3);
        assert_eq!(expanded[1].key, "impl-a");
        assert_eq!(expanded[1].fork_from.as_deref(), Some("audit"));
        assert_eq!(expanded[2].key, "impl-2");
        assert_eq!(expanded[2].workspace, TaskWorkspace::Worktree);

        // Fan-out only Decision (empty tasks, non-empty fanOut) counts as changing tasks.
        let mut fanout_only = v7_decision.clone();
        fanout_only["tasks"] = json!([]);
        fanout_only["fanOut"][0]["dependsOn"] = json!([]);
        fanout_only["fanOut"][0]["forkFrom"] = json!("coordinator");
        let parsed_only = planning.parse(&fanout_only.to_string())?;
        assert!(parsed_only.changes_tasks());

        // Direct multi-item fanOut is rejected at payload validation.
        let mut bad_direct = fanout_only.clone();
        bad_direct["fanOut"][0]["workspace"] = json!("direct");
        let err = planning.parse(&bad_direct.to_string()).unwrap_err();
        assert!(err.to_string().contains("direct 模式禁止通过 fanOut 并发无序写入主工作区"));

        // Reply intent cannot carry non-empty fanOut.
        let mut bad_reply = fanout_only.clone();
        bad_reply["intent"] = json!("reply");
        assert!(planning.parse(&bad_reply.to_string()).is_err());

        // forkFrom + reuseAttempt on the same task is rejected.
        let with_history = DecisionProtocol::new(&input(&json!({"tasks":[{"id":"t1"}]})))?;
        let conflict = json!({
            "intent": "execute",
            "title": "冲突测试",
            "message": "不能同时设置 forkFrom 和 reuseAttempt",
            "question": null,
            "targetTaskId": null,
            "fullTest": false,
            "reviewTests": false,
            "cancelTasks": [],
            "fanOut": [],
            "boardPosts": [],
            "tasks": [{
                "key": "fix",
                "title": "返修",
                "delivery": "修复",
                "dependsOn": [],
                "paths": [],
                "reusePaths": [],
                "reuseAttempt": "att-1",
                "forkFrom": "coordinator",
                "workspace": "worktree"
            }]
        });
        let err = with_history.parse(&conflict.to_string()).unwrap_err();
        assert!(err.to_string().contains("forkFrom 不能与 reuseAttempt 同时设置"));

        // Legacy v6 Decision JSON (without fanOut and without TaskSpec.forkFrom) remains compatible.
        let legacy_v6 = json!({
            "intent": "execute",
            "title": "旧协议兼容",
            "message": "省略 fanOut 与 forkFrom",
            "question": null,
            "fullTest": false,
            "reviewTests": false,
            "boardPosts": [],
            "tasks": [{
                "key": "legacy",
                "title": "旧任务",
                "delivery": "兼容解析",
                "dependsOn": [],
                "paths": [],
                "workspace": "readonly"
            }]
        });
        let parsed_legacy = planning.parse(&legacy_v6.to_string())?;
        assert!(parsed_legacy.fan_out.is_empty());
        assert_eq!(parsed_legacy.tasks[0].fork_from, None);

        let direct_legacy: TaskSpec = serde_json::from_value(json!({
            "key": "old",
            "title": "旧任务",
            "delivery": "兼容",
            "dependsOn": [],
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null
        }))?;
        assert_eq!(direct_legacy.fork_from, None);
        Ok(())
    }
}
