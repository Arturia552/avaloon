use super::{Decision, Intent, ReviewRepair};
use crate::{
    prompts::{CoordinatorPrompt, CoordinatorScene},
    repo::schema,
};
use anyhow::{Result, ensure};
use schemars::JsonSchema;
use serde_json::{Value, json};

pub(crate) const PROTOCOL_VERSION: i64 = 4;

pub(super) struct DecisionProtocol {
    pub(super) schema: String,
    validator: jsonschema::Validator,
    route_by_id: bool,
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
            ReviewFindings | Planning => json!(["reply", "clarify", "plan", "execute"]),
            Full => json!(["reply", "clarify", "plan", "execute", "merge"]),
        };
        let tasks = input.routable_tasks(scene);
        let route_by_id = !tasks.is_empty();
        if route_by_id {
            doc["$defs"]["Intent"]["enum"]
                .as_array_mut()
                .unwrap()
                .extend([
                    json!("intervene"),
                    json!("supplement"),
                    json!("clarifyTarget"),
                ]);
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
        if !scene.allows_tasks() {
            omit(&mut doc, &["tasks", "cancelTasks"]);
            doc["$defs"].as_object_mut().unwrap().remove("TaskSpec");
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
            }
        }
        Ok(Self {
            schema: doc.to_string(),
            validator: jsonschema::validator_for(&doc)?,
            route_by_id,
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
    fn choice_recommendation_preserves_option_order_and_requires_a_valid_pair() -> Result<()> {
        let protocol = DecisionProtocol::new(&input(&json!({"tasks":[]})))?;
        let mut decision = json!({
            "intent":"clarify","title":"范围","message":"确认范围",
            "fullTest":false,"reviewTests":false,"tasks":[],
            "question":{"mode":"single","prompt":"范围","options":["全部","部分"],"recommendation":null}
        });
        assert!(protocol.parse(&decision.to_string()).is_err());
        for (index, reason) in [
            (Some(0), Some("覆盖全部场景")),
            (Some(1), Some("缩小改动范围")),
            (None, None),
        ] {
            decision["question"]["recommendedIndex"] = json!(index);
            decision["question"]["recommendation"] = json!(reason);
            let parsed = protocol.parse(&decision.to_string())?;
            assert_eq!(json!(parsed.question), decision["question"]);
        }
        for (index, reason) in [
            (json!(-1), Some("越界")),
            (json!(2), Some("越界")),
            (json!(0.5), Some("非整数")),
            (json!("1"), Some("字符串")),
            (json!(0), None),
            (json!(1), Some("  ")),
            (Value::Null, Some("缺少索引")),
        ] {
            decision["question"]["recommendedIndex"] = index;
            decision["question"]["recommendation"] = json!(reason);
            assert!(protocol.parse(&decision.to_string()).is_err(), "{decision}");
        }
        Ok(())
    }

    #[test]
    fn correction_target_must_be_unique_and_in_scope() -> Result<()> {
        let context = json!({"tasks":[{"id":"a"},{"id":"b"}]});
        let protocol = DecisionProtocol::new(&input(&context))?;
        let mut decision = json!({
            "intent":"intervene","title":"导出","message":"保留列名","question":null,
            "fullTest":false,"reviewTests":false,"tasks":[],"cancelTasks":[]
        });
        assert!(protocol.parse(&decision.to_string()).is_err());
        decision["targetTaskId"] = json!("foreign");
        assert!(protocol.parse(&decision.to_string()).is_err());
        decision["targetTaskId"] = json!("a");
        protocol.parse(&decision.to_string())?;
        decision["cancelTasks"] = json!(["b"]);
        assert!(protocol.parse(&decision.to_string()).is_err());
        let context = json!({"targetTask":{"id":"b"}});
        let targeted = DecisionProtocol::new(&input(&context))?;
        let object = decision.as_object_mut().unwrap();
        object.remove("tasks");
        object.remove("cancelTasks");
        assert!(targeted.parse(&decision.to_string()).is_err());
        decision.as_object_mut().unwrap().remove("targetTaskId");
        targeted.parse(&decision.to_string())?;
        Ok(())
    }
}
