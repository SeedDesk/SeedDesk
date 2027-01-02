# Chat and repair models

Every model for Mutator chats and automatic repairs is declared in [`src/agent_models.json`](../../../src/agent_models.json); the new-chat picker, mixed-chat handovers, prices, merge-manager repair choices, and VM tests all read it. **Changing the models is an edit to that file and nothing else**; the build validates structure and references.

## Add a model, or replace one in the picker

1. Copy the closest entry in `models` and paste it as the **last** entry.
2. Assign a new `key` (`<backend>-` followed by lowercase letters, digits, and single hyphens, e.g. `claude-opus56`, `codex-astra2`). Stored chats record it, so it can never change or be reused afterwards.
3. Set the fields:
   - `backend`: `codex`, `claude`, `gemini`, or `pi`.
   - `provider_id`: model identity Codex, Claude, or Gemini uses to select the model.
   - `label`: what the picker shows under the backend's name (e.g. `Opus 5.6`).
   - `short_label`: shortest name distinguishing it from the backend's other models, for narrow buttons.
   - `usage_family` (optional): family metered together by a provider (e.g. `Opus`, `Fable`) when not `short_label`.
   - `rates` (Codex/Claude only; Gemini and Pi have no `rates`): USD per million tokens; `fast_rates` when CLI fast mode charges differently.
   - `codex_reasoning_effort` (Codex optional, e.g. `xhigh`): pins effort requested on every start and resume; forms identity `codex:<provider_id>-<effort>`, so the same provider model at another effort is a separate entry.
   - `security_priority` (optional positive int): security models, which only accounts with access may answer—their chats never start, resume, or continue without access and wait instead. Only the highest-`security_priority` offered model per provider is offered. Codex (`Daybreak Blue`) also has `codex_access_program: "daybreakBlue"` (identity `…-daybreakBlue`, requested on every turn) and is offered only while an enabled Codex account's model list confirms the exact model and program. Claude (`Mythos`) has no access program and is offered only while an enabled Claude account is marked Mythos on its Mutator Settings row—a person's mark because Claude Code lists Mythos only when feature flags load (requiring telemetry allowed), and SeedDesk's maintainer decided account readings send no telemetry. The mark drops when signed in as another account.
   - `may_bill_credits` (optional `true`): models some plans bill via paid credits even while included usage has room (as Claude bills Fable once extra usage is on), indistinguishable in usage readings; automatic repairs treat them like Codex credits.
   - `note` (optional): free text for the next reader.
4. Put the key in `picker` (to replace a model, put it in the old key's place and leave the old entry in `models`). Position sets repair ranking and Flagship status.

### Pi's one entry

Pi runs whatever models the person set up in `~/.pi/agent`, so the catalog holds a single `pi` entry and no list of them. Its `provider_id` only forms the identity `pi:<provider_id>` under which chats record it; it is never given to Pi. The model itself is a provider and an ID from Pi's own list, kept per chat beside this identity. Automatic repairs never choose Pi, because SeedDesk cannot rank a model it does not know.

Pi **>= 1.1.0** is required (`PI_MINIMUM_VERSION` in `crates/seeddesk-mutator-backend/src/agents/providers/pi/protocol.rs`): the first release whose `agent_settled` tells a stopped run from a finished one. Setup refuses older releases, and the copy Pi's own installer keeps in `~/.pi/agent/install`, which a chat's private Pi folder covers.

## Retire a model

Remove its key from `picker`; **never delete or rename its `models` entry**. Existing chats keep their model identity, and the merge manager still reads proposals and repairs it wrote. Repairs still on a retired model move to the top enabled picker row at next launch.

The same applies to retired providers (such as the six retired `cursor-*` entries): durable entries stay in `models` so stored conversations, sessions, activity journals, and merge-manager records still read, decoding as a retired provider with no launch path and never appearing in `picker`, default selection, or repair choices.

## The picker

`picker` is a list of rows (`heading` + 1–6 keys; >3 enabled models wrap into balanced visual rows, e.g. 2×2 for four, to stay readable at the smallest window). Mutator adds Mixed in a row of its own below. A model is offered at most once. The picker shows only models of backends enabled in Mutator **Settings → Providers** and accessible security models, omitting rows with no offered model; Mixed handover buttons offer the same models. Each backend's first offered model is the resume fallback for old backend-only chats.

## Automatic repairs

`picker` rows, top to bottom, are the only ranking automatic repairs use; `crates/seeddesk-workflow/src/repair_model_choice.rs` holds the one selector called by both the merge manager and flake hunt.

- **Start**: proposal-owned repairs start on the proposal's model; unowned, retired, or legacy records start on a random model of the *top enabled row* (top row offering an enabled provider's model).
- **Failure**: climbs **one row** per failure to a random eligible model (never simply the first, skipping rows with no eligible model; escalation only goes up, so the bottom row is never entered); within the top enabled row, moves to another random model of that row so it cycles.
- **Launch promotion** (no failure counted): moves up by the same rule if the provider is disabled, capacity is used up, the picker no longer offers it, or the host refused its instruction because its provider is disabled.
- **Eligibility**: provider enabled, not a security model (never chosen), no account reading says used up, and no unknown-reading failure since the last wait.
- **Codex credits / `may_bill_credits`**: a model running only on Codex credits, or marked `may_bill_credits` (Claude Fable models, whatever included usage reads), is chosen only when nothing else in the top enabled row can take the repair and is climbed past below it, so unattended repairs never spend extra usage while an included model can run.
- **Wait**: when nothing in the top enabled row can take it, or no provider is enabled, the repair waits and retries after five minutes or the earliest known reset; enabling a provider resumes it without a press.
- Flake hunt's model selector mirrors New chat; each new failure report keeps its selected model, and older reports without one start as unowned repairs.

## Flagship models

Top-row `picker` models are Flagship models: their automatic repairs may change broker/standing paths or outer gate and VM harness files (`scripts/`, `tests/vm/`, `TestJobDefinitions.json`, or job removals) without an ordinary repair hold (person-reserved decisions still require approval). Every other model—including retired models—gets that hold on those paths (not on Rust `#[test]` suites inside previewable crates). A coordinator's Changes card flags SeedDesk files under `scripts/` or `tests/vm/` written by a non-Flagship model or a Mixed chat. Putting a model in the top row therefore trusts it to repair unattended.

## What a model change costs

`crates/seeddesk-workflow`'s build script compiles the catalog into Mutator and the merge manager (which previews leave running), so a change offers **Merge untested** rather than **Try this version** and takes effect once SeedDesk is restarted.
