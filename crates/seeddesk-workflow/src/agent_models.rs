//! Every model a Mutator chat or an automatic repair can run on.
//!
//! The models are declared once, in `src/agent_models.json`, and nowhere
//! else: the build script checks that file and writes it out as the tables
//! below, and both model enums — [`RepairModel`] here and the Mutator's own
//! chat model — are declared from the same generated variant list. Adding,
//! replacing or retiring a model is an edit to that file alone;
//! `docs/agents/reference/AGENT_MODELS.md` says how.

use crate::merge_manager_protocol::{RecordedRepairBackend, RepairBackend};
use serde::{Deserialize, Serialize};

include!(concat!(env!("OUT_DIR"), "/agent_models.rs"));

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModelSpec {
    /// The durable name every record of a chat or proposal on this model
    /// carries. It never changes once a chat has been started on it.
    pub key: &'static str,
    /// The active provider that runs this model, or `None` when the model's
    /// provider has been retired and has no launch path.
    pub backend: Option<RepairBackend>,
    /// The lowercase backend name in durable context keys and diagnostics
    /// (`"codex"`, `"claude"`, `"gemini"`, or a retired name such as
    /// `"cursor"`).
    pub backend_key: &'static str,
    /// The display label of this model's backend (`"Codex"`, `"Claude"`,
    /// `"Gemini"`, or a retired name such as `"Cursor"`).
    pub backend_label: &'static str,
    /// The exact identifier the backend's CLI is given.
    pub provider_id: &'static str,
    /// Format is `backend:provider_id` plus any pinned `-effort` and `-<codex_access_program>`,
    /// separating conversations across backends or launch contracts that share a `provider_id`.
    pub context_key: &'static str,
    /// What the interface calls the model beside its backend's name.
    pub label: &'static str,
    /// The shortest name that still tells the model from every other on its
    /// backend.
    pub short_label: &'static str,
    /// The backend's name and the label, as prose names the model.
    pub full_label: &'static str,
    /// The backend's name and the short label, as the merge manager's lines
    /// name the model.
    pub repair_label: &'static str,
    /// Pinned Codex CLI reasoning effort (or `None` to use CLI config); part of model identity,
    /// enforced on every start and resume.
    pub codex_reasoning_effort: Option<&'static str>,
    /// An explicit per-turn Codex access program, independent of the model id.
    pub codex_access_program: Option<&'static str>,
    /// Set on a security model, which only an account confirmed to have
    /// access to it may answer. Of the confirmed ones of one offering, new
    /// chats are offered the one with the highest value.
    pub security_priority: Option<u32>,
    /// True if plans may bill paid credits even with included usage left (e.g., Claude Fable with
    /// extra usage); auto-repairs pick it only when no other top-row model fits, never below top
    /// row.
    pub may_bill_credits: bool,
    /// Every name a provider's usage reading may give a limit scoped to this
    /// model: its identifier, the family a provider meters it in, its label
    /// and its full label.
    pub usage_scope_names: &'static [&'static str],
    /// What a million of its tokens cost, where SeedDesk prices them.
    pub rates: Option<TokenRates>,
    /// The same in the CLI's fast mode, which is the standard rates where
    /// fast mode does not change the price.
    pub fast_rates: Option<TokenRates>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SecurityOffering {
    /// A Codex model under the Daybreak Blue access program.
    DaybreakBlue,
    /// A Claude model of the Mythos family.
    Mythos,
}

impl SecurityOffering {
    pub const fn of_backend(backend: RepairBackend) -> Option<Self> {
        match backend {
            RepairBackend::Codex => Some(Self::DaybreakBlue),
            RepairBackend::Claude => Some(Self::Mythos),
            RepairBackend::Gemini => None,
            RepairBackend::Pi => None,
        }
    }
}

impl ModelSpec {
    pub const fn is_retired_provider(&self) -> bool {
        self.backend.is_none()
    }

    /// The durable backend identity for records naming this model, including
    /// entries whose provider was retired.
    pub const fn recorded_backend(&self) -> RecordedRepairBackend {
        match self.backend {
            Some(backend) => RecordedRepairBackend::from_active(backend),
            None => RecordedRepairBackend::RetiredCursor,
        }
    }

    pub const fn security_offering(&self) -> Option<SecurityOffering> {
        if self.security_priority.is_none() {
            return None;
        }
        match self.backend {
            Some(backend) => SecurityOffering::of_backend(backend),
            None => None,
        }
    }
}

/// USD per 1M tokens. Codex input includes cached_input and ignores cache_creation*; Claude reports
/// cache reads/writes separately.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TokenRates {
    pub input: f64,
    pub cached_input: f64,
    pub output: f64,
    /// A token written into the prompt cache for five minutes.
    pub cache_creation: f64,
    pub cache_creation_1h: f64,
}

/// One row of the Mutator's new-chat picker: its heading and how many of the
/// offered models, in [`OFFERED`] order, stand in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PickerRow {
    pub heading: &'static str,
    pub models: usize,
}

macro_rules! declare_repair_model {
    ($($variant:ident = $key:literal),* $(,)?) => {
        /// Exact models a Mutator proposal may name; `LegacyUnspecified` is only for migrating
        /// durable backend-only records. New submissions require a concrete variant whose backend
        /// matches `Self::backend`.
        #[derive(
            Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize,
        )]
        pub enum RepairModel {
            $(
                #[serde(rename = $key)]
                $variant,
            )*
            #[default]
            #[serde(rename = "legacy-unspecified")]
            LegacyUnspecified,
        }

        impl RepairModel {
            pub const CATALOGUED: [RepairModel; MODELS.len()] = [$(Self::$variant),*];
        }
    };
}

agent_model_variants!(declare_repair_model);

impl RepairModel {
    /// Every model the new-chat picker offers, row by row from the top and
    /// left to right within a row, as [`OFFERED`] lists them.
    pub const PICKER: [RepairModel; OFFERED.len()] = {
        let mut offered = [RepairModel::LegacyUnspecified; OFFERED.len()];
        let mut index = 0;
        while index < offered.len() {
            offered[index] = RepairModel::CATALOGUED[OFFERED[index]];
            index += 1;
        }
        offered
    };

    pub fn picker_rows() -> impl Iterator<Item = &'static [RepairModel]> {
        let mut start = 0;
        PICKER_ROWS.iter().map(move |row| {
            let models = &Self::PICKER[start..start + row.models];
            start += row.models;
            models
        })
    }

    pub fn picker_row(self) -> Option<usize> {
        Self::picker_rows().position(|row| row.contains(&self))
    }

    /// True only for top-row picker models (Flagship); only their auto-repairs may change the
    /// broker or acceptance harness without an ordinary repair hold (person decisions still wait),
    /// while coordinator Changes cards flag harness edits by any other model.
    pub const fn is_flagship(self) -> bool {
        let mut index = 0;
        while index < PICKER_ROWS[0].models {
            if OFFERED[index] == self as usize {
                return true;
            }
            index += 1;
        }
        false
    }

    pub const fn spec(self) -> Option<&'static ModelSpec> {
        match self {
            Self::LegacyUnspecified => None,
            model => Some(&MODELS[model as usize]),
        }
    }

    pub const fn security_offering(self) -> Option<SecurityOffering> {
        match self.spec() {
            Some(spec) => spec.security_offering(),
            None => None,
        }
    }

    pub const fn backend(self) -> Option<RepairBackend> {
        match self.spec() {
            Some(spec) => spec.backend,
            None => None,
        }
    }

    pub const fn recorded_backend(self) -> Option<RecordedRepairBackend> {
        match self.spec() {
            Some(spec) => Some(spec.recorded_backend()),
            None => None,
        }
    }

    pub const fn is_retired_provider(self) -> bool {
        match self.spec() {
            Some(spec) => spec.is_retired_provider(),
            None => false,
        }
    }

    pub const fn provider_id(self) -> Option<&'static str> {
        match self.spec() {
            Some(spec) => Some(spec.provider_id),
            None => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self.spec() {
            Some(spec) => spec.repair_label,
            None => "legacy unspecified model",
        }
    }

    pub const fn codex_reasoning_effort(self) -> Option<&'static str> {
        match self.spec() {
            Some(spec) => spec.codex_reasoning_effort,
            None => None,
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self.spec() {
            Some(spec) => spec.short_label,
            None => "legacy unspecified model",
        }
    }

    /// Includes shared-billing families like Claude's `Fable`; any scoped usage window matching one
    /// of these names limits this model.
    pub const fn usage_scope_names(self) -> &'static [&'static str] {
        match self.spec() {
            Some(spec) => spec.usage_scope_names,
            None => &[],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_catalogued_model_reads_its_own_entry() {
        for (index, model) in RepairModel::CATALOGUED.into_iter().enumerate() {
            let spec = model.spec().unwrap();
            assert_eq!(spec, &MODELS[index]);
            assert_eq!(
                serde_json::to_value(model).unwrap(),
                serde_json::json!(spec.key),
                "a model is recorded by its durable key"
            );
            let qualified = format!("{}:{}", spec.backend_key, spec.provider_id);
            let mut expected = match spec.codex_reasoning_effort {
                Some(effort) => format!("{qualified}-{effort}"),
                None => qualified,
            };
            if let Some(program) = spec.codex_access_program {
                expected.push('-');
                expected.push_str(program);
            }
            assert_eq!(spec.context_key, expected);
            if spec.is_retired_provider() {
                assert_eq!(model.backend(), None, "{}", spec.key);
                assert_eq!(model.picker_row(), None, "{}", spec.key);
                assert!(!model.is_flagship(), "{}", spec.key);
                assert_eq!(spec.security_offering(), None, "{}", spec.key);
            }
            // A security model always names the access it needs, so no
            // ordinary account can answer it.
            assert_eq!(
                spec.security_offering().is_some(),
                spec.security_priority.is_some(),
                "{}",
                spec.key
            );
        }
        assert_eq!(RepairModel::LegacyUnspecified.spec(), None);
        assert_eq!(
            serde_json::from_str::<RepairModel>(r#""legacy-unspecified""#).unwrap(),
            RepairModel::LegacyUnspecified
        );
    }

    #[test]
    fn the_picker_rows_hold_exactly_the_offered_models() {
        assert_eq!(
            PICKER_ROWS.iter().map(|row| row.models).sum::<usize>(),
            OFFERED.len()
        );
        let rows = RepairModel::picker_rows().collect::<Vec<_>>();
        assert_eq!(rows.len(), PICKER_ROWS.len());
        assert_eq!(rows.concat(), RepairModel::PICKER);
        for (row, models) in rows.iter().enumerate() {
            for model in *models {
                assert_eq!(model.picker_row(), Some(row), "{}", model.label());
                assert_eq!(model.is_flagship(), row == 0, "{}", model.label());
            }
        }
        for model in RepairModel::CATALOGUED {
            if !RepairModel::PICKER.contains(&model) {
                assert_eq!(model.picker_row(), None, "{}", model.label());
                assert!(!model.is_flagship(), "{}", model.label());
            }
        }
        assert_eq!(RepairModel::LegacyUnspecified.picker_row(), None);
        assert!(!RepairModel::LegacyUnspecified.is_flagship());
        for retired_cursor in [
            RepairModel::CursorSol,
            RepairModel::CursorOpus,
            RepairModel::CursorGrok46,
            RepairModel::CursorKimi,
            RepairModel::CursorGrok,
            RepairModel::CursorAuto,
        ] {
            assert!(retired_cursor.is_retired_provider());
            assert_eq!(retired_cursor.backend(), None);
            assert_eq!(
                retired_cursor.recorded_backend(),
                Some(RecordedRepairBackend::RetiredCursor)
            );
            assert_eq!(retired_cursor.picker_row(), None);
            assert!(!retired_cursor.is_flagship());
        }
    }
}
