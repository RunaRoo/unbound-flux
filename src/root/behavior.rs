//! Vanilla `BehaviorDatabase`: `.nodes` node
//! definitions, `.behavior` trees, module expansion and `<tag>` tree
//! parameters. Trees are immutable and shared; the per-entity
//! `BehaviorState` runs inside the gameplay Lua VM next to the Lua node
//! functions (see `gameplay_lua` prelude), so no node crosses the host bridge.
use crate::assets::AssetDatabase;
use anyhow::{bail, Context, Result};
use serde_json::{json, Map as JsonMap, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{atomic::{AtomicU64, Ordering}, Arc, Mutex},
};

/// Vanilla `NodeParameterTypeNames` (EnumMap: case-insensitive).
fn parameter_type(name: &str) -> Result<&'static str> {
    Ok(match name.to_ascii_lowercase().as_str() {
        "json" => "json", "entity" => "entity", "position" => "position", "vec2" => "vec2",
        "number" => "number", "bool" => "bool", "list" => "list", "table" => "table", "string" => "string",
        _ => bail!("unknown behavior node parameter type '{name}'"),
    })
}

/// Vanilla `NodeParameterValue`: blackboard key or literal JSON.
#[derive(Debug, Clone, PartialEq)]
pub enum ParameterValue { Key(String), Json(Value) }

#[derive(Debug, Clone)]
pub struct NodeParameter { pub kind: &'static str, pub value: ParameterValue }

#[derive(Debug, Clone)]
pub struct NodeOutput { pub kind: &'static str, pub key: Option<String>, pub ephemeral: bool }

#[derive(Debug, Clone)]
pub enum BehaviorNode {
    Action { id: u64, name: String, parameters: BTreeMap<String, NodeParameter>, output: BTreeMap<String, NodeOutput> },
    Decorator { id: u64, name: String, parameters: BTreeMap<String, NodeParameter>, child: Box<BehaviorNode> },
    Sequence(Vec<BehaviorNode>),
    Selector(Vec<BehaviorNode>),
    Parallel { succeed: i64, fail: i64, children: Vec<BehaviorNode> },
    Dynamic(Vec<BehaviorNode>),
    Randomize(Vec<BehaviorNode>),
}

#[derive(Debug, Clone)]
pub struct BehaviorTree {
    pub name: String,
    pub scripts: BTreeSet<String>,
    pub functions: BTreeSet<String>,
    pub parameters: JsonMap<String, Value>,
    pub root: BehaviorNode,
}

/// Vanilla `nodeParameterValueFromJson`: `key` string, else `value`
/// (`Json::get`, which throws when absent).
fn parameter_value_from_json(json: &Value) -> Result<ParameterValue> {
    if let Some(key) = json.get("key").and_then(Value::as_str) {
        return Ok(ParameterValue::Key(key.to_owned()));
    }
    json.get("value").cloned().map(ParameterValue::Json).context("behavior parameter has neither 'key' nor 'value'")
}

/// Vanilla `jsonToNodeParameter`: `value` defaults to null.
fn node_parameter_from_json(json: &Value) -> Result<NodeParameter> {
    let kind = parameter_type(json.get("type").and_then(Value::as_str).context("node parameter requires 'type'")?)?;
    let value = match json.get("key").and_then(Value::as_str) {
        Some(key) => ParameterValue::Key(key.to_owned()),
        None => ParameterValue::Json(json.get("value").cloned().unwrap_or(Value::Null)),
    };
    Ok(NodeParameter { kind, value })
}

/// Vanilla `jsonToNodeOutput`.
fn node_output_from_json(json: &Value) -> Result<NodeOutput> {
    let kind = parameter_type(json.get("type").and_then(Value::as_str).context("node output requires 'type'")?)?;
    let key = match json.get("key") {
        None | Some(Value::Null) => None,
        Some(Value::String(key)) => Some(key.clone()),
        Some(other) => bail!("node output key must be a string, got {other}"),
    };
    Ok(NodeOutput { kind, key, ephemeral: json.get("ephemeral").and_then(Value::as_bool).unwrap_or(false) })
}

/// Vanilla `replaceBehaviorTag`.
fn replace_tag(parameter: &ParameterValue, tree: &HashMap<String, ParameterValue>) -> Result<ParameterValue> {
    let text = match parameter {
        ParameterValue::Key(key) => Some(key.as_str()),
        ParameterValue::Json(Value::String(value)) => Some(value.as_str()),
        ParameterValue::Json(_) => None,
    };
    if let Some(key) = text {
        if key.len() >= 2 && key.starts_with('<') && key.ends_with('>') {
            let tag = &key[1..key.len() - 1];
            return tree.get(tag).cloned().with_context(|| format!("No parameter specified for tag '{key}'"));
        }
    }
    Ok(parameter.clone())
}

/// Vanilla `replaceOutputBehaviorTag`.
fn replace_output_tag(output: Option<String>, tree: &HashMap<String, ParameterValue>) -> Result<Option<String>> {
    let Some(out) = output else { return Ok(None) };
    if out.len() >= 2 && out.starts_with('<') && out.ends_with('>') {
        let tag = &out[1..out.len() - 1];
        return match tree.get(tag) {
            Some(ParameterValue::Key(key)) => Ok(Some(key.clone())),
            Some(ParameterValue::Json(Value::String(key))) => Ok(Some(key.clone())),
            Some(_) => Ok(None),
            None => bail!("No parameter specified for tag '{out}'"),
        };
    }
    Ok(Some(out))
}

struct BuiltTrees {
    by_key: HashMap<String, u64>,
    by_id: HashMap<u64, Arc<BehaviorTree>>,
}

pub struct BehaviorDatabase {
    configs: HashMap<String, Arc<Value>>,
    node_parameters: HashMap<String, BTreeMap<String, NodeParameter>>,
    node_output: HashMap<String, BTreeMap<String, NodeOutput>>,
    next_node_id: AtomicU64,
    built: Mutex<BuiltTrees>,
}

/// Bound on distinct parameterised trees kept for Lua; beyond it trees are
/// still built, just not cached (memory safety for mods that build per spawn).
const MAX_CACHED_TREES: usize = 8192;

impl BehaviorDatabase {
    /// Vanilla `BehaviorDatabase::BehaviorDatabase`.
    pub fn compile(assets: &AssetDatabase) -> Result<Self> {
        let mut node_parameters = HashMap::new();
        let mut node_output = HashMap::new();
        for file in assets.scan_suffix(".nodes") {
            let nodes = assets.read_json(&file).with_context(|| format!("Could not load nodes file '{file}'"))?;
            let nodes = nodes.as_object().with_context(|| format!("nodes file '{file}' is not an object"))?;
            for (name, node) in nodes {
                let mut parameters = BTreeMap::new();
                if let Some(properties) = node.get("properties").and_then(Value::as_object) {
                    for (key, value) in properties { parameters.insert(key.clone(), node_parameter_from_json(value)?); }
                }
                let mut output = BTreeMap::new();
                if let Some(outputs) = node.get("output").and_then(Value::as_object) {
                    for (key, value) in outputs { output.insert(key.clone(), node_output_from_json(value)?); }
                }
                node_parameters.insert(name.clone(), parameters);
                node_output.insert(name.clone(), output);
            }
        }
        let mut configs = HashMap::new();
        for file in assets.scan_suffix(".behavior") {
            let config = assets.read_json(&file).with_context(|| format!("Could not load behavior file '{file}'"))?;
            let name = config.get("name").and_then(Value::as_str)
                .with_context(|| format!("behavior file '{file}' has no name"))?.to_owned();
            if configs.contains_key(&name) { bail!("Duplicate behavior tree '{name}'"); }
            configs.insert(name, config);
        }
        let database = Self {
            configs,
            node_parameters,
            node_output,
            next_node_id: AtomicU64::new(1),
            built: Mutex::new(BuiltTrees { by_key: HashMap::new(), by_id: HashMap::new() }),
        };
        // Like Vanilla, a tree that cannot be built stops the start. The trees
        // themselves are built again when a creature needs one: all of a big
        // mod set, with every module written out, take gigabytes.
        for (name, config) in &database.configs {
            database.build_tree(config, &HashMap::new())
                .with_context(|| format!("build behavior tree '{name}'"))?;
        }
        Ok(database)
    }

    pub fn tree_count(&self) -> usize { self.configs.len() }

    /// Vanilla `BehaviorDatabase::behaviorConfig`.
    pub fn behavior_config(&self, name: &str) -> Result<Arc<Value>> {
        self.configs.get(name).cloned().with_context(|| format!("No such behavior tree '{name}'"))
    }

    /// Vanilla `makeBehaviorLuaCallbacks` "behavior" tree selection, returning
    /// a stable id for the Lua side's tree cache.
    pub fn resolve(&self, config: &Value, parameters: &JsonMap<String, Value>) -> Result<u64> {
        let key = match config {
            Value::String(name) if parameters.is_empty() => format!("n:{name}"),
            _ => format!("c:{}\u{0}{}", serde_json::to_string(config)?, serde_json::to_string(parameters)?),
        };
        if let Some(id) = self.built.lock().map_err(|_| anyhow::anyhow!("behavior cache poisoned"))?.by_key.get(&key) {
            return Ok(*id);
        }
        let tree = match config {
            Value::String(name) if parameters.is_empty() =>
                Arc::new(self.build_tree(self.behavior_config(name)?.as_ref(), &HashMap::new())?),
            Value::String(name) => {
                let mut tree_config = self.behavior_config(name)?.as_ref().clone();
                let merged = crate::entity::creature::merge(
                    tree_config.get("parameters").cloned().unwrap_or(Value::Null), Value::Object(parameters.clone()));
                tree_config["parameters"] = merged;
                Arc::new(self.build_tree(&tree_config, &HashMap::new())?)
            }
            Value::Object(_) => {
                let mut tree_config = config.clone();
                let base = tree_config.get("parameters").cloned().unwrap_or_else(|| json!({}));
                tree_config["parameters"] = crate::entity::creature::merge(base, Value::Object(parameters.clone()));
                Arc::new(self.build_tree(&tree_config, &HashMap::new())?)
            }
            other => bail!("behavior config must be a tree name or object, got {other}"),
        };
        let mut built = self.built.lock().map_err(|_| anyhow::anyhow!("behavior cache poisoned"))?;
        let id = self.next_node_id.fetch_add(1, Ordering::Relaxed) | (1 << 62);
        built.by_id.insert(id, tree);
        if built.by_key.len() < MAX_CACHED_TREES { built.by_key.insert(key, id); }
        Ok(id)
    }

    /// JSON form of a resolved tree for the Lua BehaviorState.
    pub fn tree_json(&self, id: u64) -> Result<Value> {
        let built = self.built.lock().map_err(|_| anyhow::anyhow!("behavior cache poisoned"))?;
        let tree = built.by_id.get(&id).with_context(|| format!("unknown behavior tree id {id}"))?;
        let mut value = json!({
            "name": tree.name,
            "scripts": tree.scripts.iter().collect::<Vec<_>>(),
            "functions": tree.functions.iter().collect::<Vec<_>>(),
        });
        value["root"] = node_json(&tree.root);
        Ok(value)
    }

    /// Vanilla `BehaviorDatabase::buildTree`.
    fn build_tree(&self, config: &Value, overrides: &HashMap<String, ParameterValue>) -> Result<BehaviorTree> {
        let scripts = match config.get("scripts") {
            None | Some(Value::Null) => BTreeSet::new(),
            Some(value) => value.as_array().context("behavior 'scripts' must be a list")?
                .iter().map(|s| s.as_str().map(str::to_owned).context("behavior script must be a string"))
                .collect::<Result<_>>()?,
        };
        let name = config.get("name").and_then(Value::as_str).context("behavior tree requires 'name'")?.to_owned();
        let tree_parameters = config.get("parameters").and_then(Value::as_object).cloned().unwrap_or_default();
        let mut parameters = HashMap::new();
        for (key, value) in &tree_parameters { parameters.insert(key.clone(), ParameterValue::Json(value.clone())); }
        for (key, value) in overrides { parameters.insert(key.clone(), value.clone()); }
        let mut tree = BehaviorTree { name, scripts, functions: BTreeSet::new(), parameters: tree_parameters, root: BehaviorNode::Sequence(Vec::new()) };
        let root = self.behavior_node(config.get("root").context("behavior tree requires 'root'")?, &parameters, &mut tree)?;
        tree.root = root;
        Ok(tree)
    }

    /// Vanilla `BehaviorDatabase::behaviorNode`.
    fn behavior_node(&self, json: &Value, tree_parameters: &HashMap<String, ParameterValue>, tree: &mut BehaviorTree) -> Result<BehaviorNode> {
        let node_type = json.get("type").and_then(Value::as_str).context("behavior node requires 'type'")?;
        let name = json.get("name").and_then(Value::as_str).context("behavior node requires 'name'")?;
        let parameter_config = json.get("parameters").and_then(Value::as_object).cloned().unwrap_or_default();
        // BehaviorNodeTypeNames / CompositeTypeNames are EnumMaps, which
        // match case-insensitively (assets write "composite", "sequence").
        let node_type = node_type.to_ascii_lowercase();
        let node_type = node_type.as_str();
        if node_type == "module" {
            let mut module_parameters = tree_parameters.clone();
            for (key, value) in &parameter_config {
                module_parameters.insert(key.clone(), replace_tag(&parameter_value_from_json(value)?, tree_parameters)?);
            }
            let config = self.configs.get(name).with_context(|| format!("No such behavior module '{name}'"))?;
            let module = self.build_tree(config, &module_parameters)?;
            tree.scripts.extend(module.scripts);
            tree.functions.extend(module.functions);
            return Ok(module.root);
        }
        let mut parameters = self.node_parameters.get(name).cloned()
            .with_context(|| format!("behavior node '{name}' is not defined in any .nodes file"))?;
        for (key, parameter) in parameters.iter_mut() {
            if let Some(value) = parameter_config.get(key) { parameter.value = parameter_value_from_json(value)?; }
            parameter.value = replace_tag(&parameter.value, tree_parameters)?;
        }
        match node_type {
            "action" => {
                tree.functions.insert(name.to_owned());
                let output_config = json.get("output").and_then(Value::as_object).cloned().unwrap_or_default();
                let mut output = self.node_output.get(name).cloned().unwrap_or_default();
                for (key, out) in output.iter_mut() {
                    let configured = output_config.get(key).and_then(Value::as_str).map(str::to_owned).or(out.key.clone());
                    out.key = replace_output_tag(configured, tree_parameters)?;
                }
                Ok(BehaviorNode::Action { id: self.node_id(), name: name.to_owned(), parameters, output })
            }
            "decorator" => {
                tree.functions.insert(name.to_owned());
                let child = self.behavior_node(json.get("child").context("decorator requires 'child'")?, tree_parameters, tree)?;
                Ok(BehaviorNode::Decorator { id: self.node_id(), name: name.to_owned(), parameters, child: Box::new(child) })
            }
            "composite" => {
                let children = match json.get("children") {
                    None | Some(Value::Null) => Vec::new(),
                    Some(value) => value.as_array().context("composite 'children' must be a list")?
                        .iter().map(|child| self.behavior_node(child, tree_parameters, tree)).collect::<Result<_>>()?,
                };
                Ok(match name.to_ascii_lowercase().as_str() {
                    "sequence" => BehaviorNode::Sequence(children),
                    "selector" => BehaviorNode::Selector(children),
                    "parallel" => {
                        // ParallelNode: optInt of the literal value, -1 = all children.
                        let count = |key: &str| -> Result<i64> {
                            let parameter = parameters.get(key).with_context(|| format!("Parallel node has no '{key}' parameter"))?;
                            let value = match &parameter.value {
                                ParameterValue::Json(value) => value.as_i64().or_else(|| value.as_f64().map(|v| v as i64)).unwrap_or(-1),
                                ParameterValue::Key(_) => bail!("Parallel '{key}' must be a literal value"),
                            };
                            Ok(if value == -1 { children.len() as i64 } else { value })
                        };
                        BehaviorNode::Parallel { succeed: count("success")?, fail: count("fail")?, children }
                    }
                    "dynamic" => BehaviorNode::Dynamic(children),
                    "randomize" => BehaviorNode::Randomize(children),
                    other => bail!("Composite node type '{other}' could not be created from JSON"),
                })
            }
            other => bail!("Behavior node type '{other}' could not be created from JSON"),
        }
    }

    fn node_id(&self) -> u64 { self.next_node_id.fetch_add(1, Ordering::Relaxed) }
}

fn parameters_json(parameters: &BTreeMap<String, NodeParameter>) -> Value {
    let mut out = JsonMap::new();
    for (name, parameter) in parameters {
        let entry = match &parameter.value {
            ParameterValue::Key(key) => json!({"t": parameter.kind, "k": key}),
            ParameterValue::Json(value) => json!({"t": parameter.kind, "v": value}),
        };
        out.insert(name.clone(), entry);
    }
    Value::Object(out)
}

fn node_json(node: &BehaviorNode) -> Value {
    // `json!` copies the values it is given: subtrees are moved in instead,
    // or a deep tree is copied once per level.
    let with = |mut value: Value, fields: Vec<(&str, Value)>| {
        if let Value::Object(map) = &mut value { map.extend(fields.into_iter().map(|(key, field)| (key.to_owned(), field))); }
        value
    };
    let children = |list: &Vec<BehaviorNode>| ("c", Value::Array(list.iter().map(node_json).collect()));
    match node {
        BehaviorNode::Action { id, name, parameters, output } => {
            let outputs = output.iter()
                .map(|(key, out)| (key.clone(), json!({"t": out.kind, "k": out.key, "e": out.ephemeral})))
                .collect::<JsonMap<_, _>>();
            with(json!({"k": "action", "id": id, "n": name}), vec![("p", parameters_json(parameters)), ("o", Value::Object(outputs))])
        }
        BehaviorNode::Decorator { id, name, parameters, child } =>
            with(json!({"k": "decorator", "id": id, "n": name}), vec![("p", parameters_json(parameters)), ("c", node_json(child))]),
        BehaviorNode::Sequence(list) => with(json!({"k": "sequence"}), vec![children(list)]),
        BehaviorNode::Selector(list) => with(json!({"k": "selector"}), vec![children(list)]),
        BehaviorNode::Parallel { succeed, fail, children: list } =>
            with(json!({"k": "parallel", "s": succeed, "f": fail}), vec![children(list)]),
        BehaviorNode::Dynamic(list) => with(json!({"k": "dynamic"}), vec![children(list)]),
        BehaviorNode::Randomize(list) => with(json!({"k": "randomize"}), vec![children(list)]),
    }
}
