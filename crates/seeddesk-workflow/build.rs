use serde::Deserialize;
use std::{collections::BTreeSet, fmt::Write as _, fs, path::Path};

/// Single source of truth for all chat and repair models (`docs/agents/reference/AGENT_MODELS.md`),
/// compiled into `src/agent_models.rs`; relative path assumes Cargo runs `build.rs` two levels
/// below repo root.
const AGENT_MODELS: &str = "../../src/agent_models.json";

fn main() {
    // Must be a literal path; src/preview_closure.rs parses rerun-if-changed literals statically.
    println!("cargo:rerun-if-changed=../../src/agent_models.json");
    #[allow(clippy::disallowed_methods)]
    // host-open: a build script runs while this package compiles, never in a host process beside a gate
    let catalog = fs::read_to_string(AGENT_MODELS)
        .unwrap_or_else(|error| panic!("read {AGENT_MODELS}: {error}"));
    let generated =
        agent_models(&catalog).unwrap_or_else(|error| panic!("{AGENT_MODELS}: {error}"));
    let out = std::env::var_os("OUT_DIR").expect("Cargo names OUT_DIR for a build script");
    // atomic-write: exempt OUT_DIR is private to this build, and the compiler
    // reads the file only after this script has exited.
    // host-open: a build script runs while this package compiles, never in a
    // host process beside a gate.
    #[allow(clippy::disallowed_methods)]
    fs::write(Path::new(&out).join("agent_models.rs"), generated)
        .expect("write the generated agent model catalog");
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    #[serde(rename = "about")]
    _about: String,
    picker: Vec<PickerRow>,
    models: Vec<Model>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PickerRow {
    heading: String,
    models: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Model {
    key: String,
    #[serde(default, rename = "note")]
    _note: Option<String>,
    backend: String,
    provider_id: String,
    label: String,
    short_label: String,
    #[serde(default)]
    usage_family: Option<String>,
    #[serde(default)]
    codex_reasoning_effort: Option<String>,
    #[serde(default)]
    codex_access_program: Option<String>,
    #[serde(default)]
    security_priority: Option<u32>,
    #[serde(default)]
    may_bill_credits: bool,
    #[serde(default)]
    rates: Option<Rates>,
    #[serde(default)]
    fast_rates: Option<Rates>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rates {
    input: f64,
    cached_input: f64,
    output: f64,
    cache_creation: f64,
    cache_creation_1h: f64,
}

/// The most options one picker row group may declare. Groups with more than
/// three offered models wrap into balanced subrows (such as 2x2 for four) so
/// every tile stays readable at the smallest window the Mutator supports.
const MAX_PICKER_ROW: usize = 6;

/// Validates the catalog and emits Rust for a macro declaring both model enums' variants and
/// durable keys, plus constant metadata tables.
fn agent_models(source: &str) -> Result<String, String> {
    let catalog: Catalog = serde_json::from_str(source).map_err(|error| error.to_string())?;
    let models = &catalog.models;
    if models.is_empty() {
        return Err("models must name at least one model".to_owned());
    }
    let index_of = |key: &str, field: &str| {
        models
            .iter()
            .position(|model| model.key == key)
            .ok_or_else(|| {
                format!("{field} names {key:?}, which no entry in models has as its key")
            })
    };

    let mut variants = BTreeSet::new();
    let mut context_keys = BTreeSet::new();
    for model in models {
        let key = &model.key;
        if key.is_empty()
            || !key
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
            || key.starts_with('-')
            || key.ends_with('-')
            || key.contains("--")
        {
            return Err(format!(
                "key {key:?} must be lowercase letters, digits and single hyphens"
            ));
        }
        let Some(backend) = parse_backend(&model.backend) else {
            return Err(format!(
                "{key}: backend must be \"codex\", \"claude\", \"gemini\" or retired \"cursor\""
            ));
        };
        if !key.starts_with(&format!("{}-", model.backend)) {
            return Err(format!(
                "{key}: a key starts with its backend, as in \"{}-…\"",
                model.backend
            ));
        }
        if key == "legacy-unspecified" {
            return Err(
                "legacy-unspecified is reserved for records that predate exact models".to_owned(),
            );
        }
        if !variants.insert(variant(key)) {
            return Err(format!(
                "{key}: another key spells the same name once its hyphens are removed"
            ));
        }
        for (field, value) in [
            ("provider_id", &model.provider_id),
            ("label", &model.label),
            ("short_label", &model.short_label),
        ] {
            if value.trim().is_empty() || value.trim() != value {
                return Err(format!(
                    "{key}: {field} must be non-empty text without surrounding spaces"
                ));
            }
        }
        match (&model.codex_reasoning_effort, model.backend.as_str()) {
            (Some(effort), "codex")
                if !effort.is_empty() && effort.bytes().all(|byte| byte.is_ascii_lowercase()) => {}
            (Some(_), _) => {
                return Err(format!(
                    "{key}: codex_reasoning_effort is a lowercase word, on a Codex model only"
                ));
            }
            (None, _) => {}
        }
        match (
            model.backend.as_str(),
            model.codex_access_program.as_deref(),
            model.security_priority,
        ) {
            (_, None, None) => {}
            ("codex", Some("daybreakBlue"), Some(1..)) | ("claude", None, Some(1..)) => {}
            _ => {
                return Err(format!(
                    "{key}: a security model has a positive security_priority, beside the \
                     daybreakBlue codex_access_program on a Codex model and no access program \
                     on a Claude one"
                ));
            }
        }
        if !context_keys.insert(context_key(model)) {
            return Err(format!(
                "{key}: another model has the same backend, provider_id, reasoning effort and access program"
            ));
        }
        match (backend, &model.rates) {
            (BackendKind::Retired(_), None) => {}
            (BackendKind::Retired(_), Some(_)) => {
                return Err(format!("{key}: a retired-provider model has no rates"));
            }
            (BackendKind::Active("Gemini") | BackendKind::Active("Pi"), None) => {}
            (BackendKind::Active("Gemini"), Some(_)) => {
                return Err(format!("{key}: a Gemini model has no rates"));
            }
            (BackendKind::Active("Pi"), Some(_)) => {
                return Err(format!("{key}: a Pi model has no rates"));
            }
            (BackendKind::Active(_), Some(_)) => {}
            (BackendKind::Active(_), None) => {
                return Err(format!("{key}: a Codex or Claude model has rates"));
            }
        }
        if model.fast_rates.is_some() && model.rates.is_none() {
            return Err(format!("{key}: fast_rates needs rates"));
        }
        for rates in [&model.rates, &model.fast_rates].into_iter().flatten() {
            let values = [
                rates.input,
                rates.cached_input,
                rates.output,
                rates.cache_creation,
                rates.cache_creation_1h,
            ];
            if values.iter().any(|rate| !rate.is_finite() || *rate < 0.0) {
                return Err(format!(
                    "{key}: every rate is a dollar price of zero or more"
                ));
            }
        }
    }

    let mut offered = Vec::new();
    for row in &catalog.picker {
        if row.heading.trim().is_empty() {
            return Err("every picker row needs a heading".to_owned());
        }
        if row.models.is_empty() || row.models.len() > MAX_PICKER_ROW {
            return Err(format!(
                "picker row {:?} must hold one to {MAX_PICKER_ROW} models",
                row.heading
            ));
        }
        for key in &row.models {
            let index = index_of(key, &format!("picker row {:?}", row.heading))?;
            if matches!(
                parse_backend(&models[index].backend),
                Some(BackendKind::Retired(_))
            ) {
                return Err(format!(
                    "picker row {:?} offers {key:?}, whose provider is retired",
                    row.heading
                ));
            }
            if offered.contains(&index) {
                return Err(format!("picker offers {key:?} twice"));
            }
            offered.push(index);
        }
    }
    if offered.is_empty() {
        return Err("picker must offer at least one model".to_owned());
    }

    let mut out =
        String::from("// Generated by crates/seeddesk-workflow/build.rs from src/agent_models.json. Edit that file.\n\n");
    out.push_str(
        "/// Hand every catalogued model, as `Variant = \"durable-key\"` in the\n\
         /// catalog's order, to the macro named by `$callback`.\n\
         #[macro_export]\n#[doc(hidden)]\nmacro_rules! agent_model_variants {\n    ($callback:ident) => {\n        $callback! {\n",
    );
    for model in models {
        let _ = writeln!(
            out,
            "            {} = {:?},",
            variant(&model.key),
            model.key
        );
    }
    out.push_str("        }\n    };\n}\n\n");

    let _ = writeln!(out, "pub const MODELS: [ModelSpec; {}] = [", models.len());
    for model in models {
        let backend_kind = parse_backend(&model.backend).expect("validated backend");
        let backend_expr = match backend_kind {
            BackendKind::Active(variant) => format!("Some(RepairBackend::{variant})"),
            BackendKind::Retired(_) => "None".to_owned(),
        };
        let backend_label = backend_kind.label();
        let full_label = format!("{backend_label} {}", model.label);
        let mut scope = Vec::<String>::new();
        for name in [
            model.provider_id.clone(),
            model.short_label.clone(),
            model
                .usage_family
                .clone()
                .unwrap_or_else(|| model.short_label.clone()),
            model.label.clone(),
            full_label.clone(),
        ] {
            if !scope.contains(&name) {
                scope.push(name);
            }
        }
        let _ = writeln!(
            out,
            "    ModelSpec {{\n        key: {key:?},\n        backend: {backend_expr},\n        backend_key: {backend_key:?},\n        backend_label: {backend_label:?},\n        provider_id: {provider:?},\n        context_key: {context:?},\n        label: {label:?},\n        short_label: {short:?},\n        full_label: {full_label:?},\n        repair_label: {repair_label:?},\n        codex_reasoning_effort: {effort},\n        codex_access_program: {access_program},\n        security_priority: {security_priority:?},\n        may_bill_credits: {may_bill_credits},\n        usage_scope_names: &[{scope}],\n        rates: {rates},\n        fast_rates: {fast_rates},\n    }},",
            key = model.key,
            backend_key = model.backend,
            provider = model.provider_id,
            context = context_key(model),
            effort = model
                .codex_reasoning_effort
                .as_ref()
                .map_or_else(|| "None".to_owned(), |effort| format!("Some({effort:?})")),
            access_program = model.codex_access_program.as_ref()
                .map_or_else(|| "None".to_owned(), |program| format!("Some({program:?})")),
            security_priority = model.security_priority,
            may_bill_credits = model.may_bill_credits,
            label = model.label,
            short = model.short_label,
            repair_label = format!("{backend_label} {}", model.short_label),
            scope = scope.iter().map(|name| format!("{name:?}")).collect::<Vec<_>>().join(", "),
            rates = rates(model.rates.as_ref()),
            fast_rates = rates(model.fast_rates.as_ref().or(model.rates.as_ref())),
        );
    }
    out.push_str("];\n\n");

    let _ = writeln!(
        out,
        "pub const OFFERED: [usize; {}] = {offered:?};\n",
        offered.len()
    );
    let _ = writeln!(
        out,
        "pub const PICKER_ROWS: [PickerRow; {}] = [",
        catalog.picker.len()
    );
    for row in &catalog.picker {
        let _ = writeln!(
            out,
            "    PickerRow {{ heading: {:?}, models: {} }},",
            row.heading,
            row.models.len()
        );
    }
    out.push_str("];\n");
    Ok(out)
}

/// `backend:provider_id`, followed by any pinned effort and access program,
/// so different launch contracts never share native state or a saved identity.
fn context_key(model: &Model) -> String {
    let mut key = format!("{}:{}", model.backend, model.provider_id);
    if let Some(effort) = &model.codex_reasoning_effort {
        key.push('-');
        key.push_str(effort);
    }
    if let Some(program) = &model.codex_access_program {
        key.push('-');
        key.push_str(program);
    }
    key
}

fn variant(key: &str) -> String {
    key.split('-')
        .map(|word| {
            let mut letters = word.chars();
            letters.next().map_or_else(String::new, |first| {
                first.to_ascii_uppercase().to_string() + letters.as_str()
            })
        })
        .collect()
}

#[derive(Clone, Copy)]
enum BackendKind {
    Active(&'static str),
    Retired(&'static str),
}

impl BackendKind {
    const fn label(self) -> &'static str {
        match self {
            Self::Active(label) | Self::Retired(label) => label,
        }
    }
}

fn parse_backend(backend: &str) -> Option<BackendKind> {
    match backend {
        "codex" => Some(BackendKind::Active("Codex")),
        "claude" => Some(BackendKind::Active("Claude")),
        "gemini" => Some(BackendKind::Active("Gemini")),
        "pi" => Some(BackendKind::Active("Pi")),
        "cursor" => Some(BackendKind::Retired("Cursor")),
        _ => None,
    }
}

fn rates(rates: Option<&Rates>) -> String {
    rates.map_or_else(
        || "None".to_owned(),
        |rates| {
            format!(
                "Some(TokenRates {{ input: {:?}, cached_input: {:?}, output: {:?}, cache_creation: {:?}, cache_creation_1h: {:?} }})",
                rates.input,
                rates.cached_input,
                rates.output,
                rates.cache_creation,
                rates.cache_creation_1h
            )
        },
    )
}
