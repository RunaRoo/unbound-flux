//! Rust port of Vanilla `PatternedNameGenerator`.

use crate::{assets::AssetDatabase, worldgen::random::RandomSource};
use anyhow::{bail, Context, Result};
use serde_json::Value as JsonValue;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone)]
struct MarkovSource {
    prefix_size: usize,
    end_size: usize,
    starts: Vec<String>,
    chains: BTreeMap<String, Vec<String>>,
    ends: BTreeSet<String>,
}

#[derive(Debug, Clone)]
pub struct PatternedNameGenerator {
    markov_sources: BTreeMap<String, MarkovSource>,
    profanity_filter: BTreeSet<String>,
}

impl PatternedNameGenerator {
    pub fn compile(assets: &AssetDatabase) -> Result<Self> {
        let mut markov_sources = BTreeMap::new();
        for path in assets.scan_suffix(".namesource") {
            let source = assets
                .read_json(&path)
                .with_context(|| format!("read Vanilla name source {path}"))?;
            let object = source
                .as_object()
                .with_context(|| format!("Vanilla name source {path} must be a JSON object"))?;
            let name = object
                .get("name")
                .and_then(JsonValue::as_str)
                .with_context(|| format!("Vanilla name source {path} is missing string name"))?;
            if markov_sources.contains_key(name) {
                bail!("duplicate Vanilla name source '{name}' in {path}");
            }
            let prefix_size = optional_usize(object.get("prefixSize"), 1, &path, "prefixSize")?;
            let end_size = optional_usize(object.get("endSize"), 1, &path, "endSize")?;
            let names = object
                .get("sourceNames")
                .and_then(JsonValue::as_array)
                .with_context(|| format!("Vanilla name source {path} is missing sourceNames array"))?
                .iter()
                .enumerate()
                .map(|(index, value)| {
                    value
                        .as_str()
                        .map(str::to_owned)
                        .with_context(|| format!("{path}.sourceNames[{index}] must be a string"))
                })
                .collect::<Result<Vec<_>>>()?;
            markov_sources.insert(
                name.to_owned(),
                make_markov_source(prefix_size, end_size, names),
            );
        }

        let profanity = assets
            .read_json("/names/profanityfilter.config")
            .context("read Vanilla /names/profanityfilter.config")?;
        let profanity_filter = profanity
            .as_array()
            .context("/names/profanityfilter.config must be a JSON array")?
            .iter()
            .enumerate()
            .map(|(index, value)| {
                value
                    .as_str()
                    .map(|value| value.to_lowercase())
                    .with_context(|| format!("/names/profanityfilter.config[{index}] must be a string"))
            })
            .collect::<Result<BTreeSet<_>>>()?;

        Ok(Self {
            markov_sources,
            profanity_filter,
        })
    }

    pub fn generate_name(&self, assets: &AssetDatabase, rules_asset: &str, seed: u64) -> Result<String> {
        let rules = assets
            .read_json(rules_asset)
            .with_context(|| format!("read Vanilla name rules {rules_asset}"))?;
        let rules = rules
            .as_array()
            .with_context(|| format!("Vanilla name rules {rules_asset} must be a JSON array"))?;
        let mut random = RandomSource::new(seed);
        let mut result = String::new();
        let mut tries = 100usize;
        while (result.is_empty() || self.is_profane(&result)) && tries > 0 {
            tries -= 1;
            result = self.process_rule(rules, &mut random)?;
        }
        Ok(result)
    }

    /// `PatternedNameGenerator::generateName(rulesAsset, RandomSource&)`:
    /// consumes the caller's random stream (NPC / species generation).
    pub fn generate_name_with(&self, assets: &AssetDatabase, rules_asset: &str, random: &mut RandomSource) -> Result<String> {
        let rules = assets
            .read_json(rules_asset)
            .with_context(|| format!("read Vanilla name rules {rules_asset}"))?;
        let rules = rules
            .as_array()
            .with_context(|| format!("Vanilla name rules {rules_asset} must be a JSON array"))?;
        let mut result = String::new();
        let mut tries = 100usize;
        while (result.is_empty() || self.is_profane(&result)) && tries > 0 {
            tries -= 1;
            result = self.process_rule(rules, random)?;
        }
        Ok(result)
    }

    fn process_rule(&self, rule: &[JsonValue], random: &mut RandomSource) -> Result<String> {
        if rule.is_empty() {
            return Ok(String::new());
        }

        let mut mode = "alts";
        let mut index = 0usize;
        let mut title_case = false;
        let mut meta = None;
        if let Some(object) = rule[0].as_object() {
            mode = object.get("mode").and_then(JsonValue::as_str).unwrap_or(mode);
            title_case = object
                .get("titleCase")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false);
            meta = Some(object);
            index = 1;
        }

        let mut result = match mode {
            "serie" => {
                let mut output = String::new();
                for entry in &rule[index..] {
                    if let Some(nested) = entry.as_array() {
                        output.push_str(&self.process_rule(nested, random)?);
                    } else {
                        output.push_str(entry.as_str().context("Vanilla serie name rule entry must be a string or array")?);
                    }
                }
                output
            }
            "alts" => {
                if index >= rule.len() {
                    bail!("Vanilla alts name rule contains no alternatives");
                }
                let selected = random.u64_range(index as u64, (rule.len() - 1) as u64) as usize;
                let entry = &rule[selected];
                if let Some(nested) = entry.as_array() {
                    self.process_rule(nested, random)?
                } else {
                    entry
                        .as_str()
                        .context("Vanilla alts name rule entry must be a string or array")?
                        .to_owned()
                }
            }
            "markov" => {
                let meta = meta.context("Vanilla markov name rule requires metadata object")?;
                let source_name = meta
                    .get("source")
                    .and_then(JsonValue::as_str)
                    .context("Vanilla markov name rule is missing source")?;
                let source = self
                    .markov_sources
                    .get(source_name)
                    .with_context(|| format!("unknown Vanilla name source '{source_name}'"))?;
                let length_range = meta
                    .get("targetLength")
                    .and_then(JsonValue::as_array)
                    .context("Vanilla markov name rule is missing targetLength array")?;
                if length_range.len() < 2 {
                    bail!("Vanilla markov targetLength requires [min,max]");
                }
                let min = json_u64(&length_range[0], "targetLength[0]")?;
                let max = json_u64(&length_range[1], "targetLength[1]")?;
                if max < min {
                    bail!("Vanilla markov targetLength maximum is below minimum");
                }
                if source.starts.is_empty() {
                    bail!("Vanilla name source '{source_name}' has no usable starts");
                }
                let target = random.u64_range(min, max) as usize;
                let mut tries = 0usize;
                let mut piece;
                loop {
                    tries += 1;
                    let start_index = random.u64_range(0, (source.starts.len() - 1) as u64) as usize;
                    piece = source.starts[start_index].clone();
                    while char_len(&piece) < target
                        || !source.ends.contains(&suffix_chars(&piece, source.end_size))
                    {
                        let link = suffix_chars(&piece, source.prefix_size);
                        let Some(chain) = source.chains.get(&link) else { break; };
                        if chain.is_empty() { break; }
                        let chain_index = random.u64_range(0, (chain.len() - 1) as u64) as usize;
                        piece.push_str(&chain[chain_index]);
                    }
                    if char_len(&piece) <= max as usize || tries >= 10 {
                        break;
                    }
                }
                piece
            }
            other => bail!("unknown Vanilla name rule mode '{other}'"),
        };

        if title_case {
            result = title_case_vanilla(&result);
        }
        Ok(result)
    }

    fn is_profane(&self, name: &str) -> bool {
        let match_name = rot13(&name.to_lowercase());
        self.profanity_filter
            .iter()
            .any(|naughty_word| match_name.contains(naughty_word))
    }
}

fn make_markov_source(prefix_size: usize, end_size: usize, source_names: Vec<String>) -> MarkovSource {
    let mut source = MarkovSource {
        prefix_size,
        end_size,
        starts: Vec::new(),
        chains: BTreeMap::new(),
        ends: BTreeSet::new(),
    };

    for source_name in source_names {
        let source_name = source_name.to_lowercase();
        let chars = source_name.chars().collect::<Vec<_>>();
        if chars.len() < prefix_size || chars.len() < end_size {
            continue;
        }
        source
            .ends
            .insert(chars[chars.len() - end_size..].iter().collect());
        for index in 0..=chars.len() - prefix_size {
            let prefix = chars[index..index + prefix_size].iter().collect::<String>();
            if index == 0 {
                source.starts.push(prefix.clone());
            }
            if index + prefix_size < chars.len() {
                source
                    .chains
                    .entry(prefix)
                    .or_default()
                    .push(chars[index + prefix_size].to_string());
            }
        }
    }
    source
}

fn optional_usize(value: Option<&JsonValue>, default: usize, path: &str, key: &str) -> Result<usize> {
    let Some(value) = value else { return Ok(default); };
    usize::try_from(json_u64(value, key)?)
        .with_context(|| format!("{path}.{key} does not fit usize"))
}

fn json_u64(value: &JsonValue, subject: &str) -> Result<u64> {
    value
        .as_u64()
        .or_else(|| value.as_i64().and_then(|value| u64::try_from(value).ok()))
        .with_context(|| format!("{subject} must be a non-negative integer"))
}

fn char_len(value: &str) -> usize {
    value.chars().count()
}

fn suffix_chars(value: &str, count: usize) -> String {
    let chars = value.chars().collect::<Vec<_>>();
    let start = chars.len().saturating_sub(count);
    chars[start..].iter().collect()
}

fn title_case_vanilla(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut cap_next = true;
    for character in value.chars() {
        if cap_next {
            output.extend(character.to_uppercase());
        } else {
            output.extend(character.to_lowercase());
        }
        cap_next = !character.is_alphabetic();
    }
    output
}

fn rot13(value: &str) -> String {
    value
        .chars()
        .map(|character| match character {
            'a'..='m' | 'A'..='M' => char::from_u32(character as u32 + 13).unwrap_or(character),
            'n'..='z' | 'N'..='Z' => char::from_u32(character as u32 - 13).unwrap_or(character),
            _ => character,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{rot13, title_case_vanilla};

    #[test]
    fn vanilla_title_case_capitalizes_after_non_letters() {
        assert_eq!(title_case_vanilla("hello-world O'MALLEY"), "Hello-World O'Malley");
    }

    #[test]
    fn rot13_matches_star_string_ascii_behavior() {
        assert_eq!(rot13("Abc-Nop"), "Nop-Abc");
    }
}
