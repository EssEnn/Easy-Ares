//! One click (`docs/simple-mode.md` section 5): a configuration applied, and
//! its model loaded, before anything says it is ready.
//!
//! The settings come from the recommendation, sized by an estimate. Where
//! Ares turns out to have less room than estimated (another program took
//! VRAM, a model the estimate knows less well), the context is shortened to
//! what Ares says it holds and applied again, as a revision Undo reverses.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::Result;
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::ares::AresClient;
use crate::bench::config_number;
use crate::recommend::{MIN_USEFUL_CONTEXT, tokens};
use crate::state::AppState;
use crate::store::Config;
use crate::util::now_secs;

/// Loads of one setup: the first, and shorter contexts after it.
const MAX_LOADS: usize = 5;
/// The longest wait for one load: a large model read from a slow disk.
const LOAD_TIMEOUT: Duration = Duration::from_secs(900);
/// Crashes of Ares while it loads the model before the setup gives up: each
/// restart would load it again, tens of GB at a time.
const MAX_CRASHES: u32 = 2;

/// Applies configuration `id`, loads it, and shortens its context while Ares
/// has no room for it. Says what Ares runs now, or why it does not.
pub async fn run(state: &AppState, operation: &str, id: &str) -> Result<String> {
    let progress = |message: &str| state.update_operation(operation, "running", message, None);
    let first = context_of(state, id);
    let picked = recommended_context(state, id);
    let mut why = "";
    // The longest context that loaded, though without the drafter, and why it
    // was not longer.
    let mut longest: Option<(Config, &str)> = None;
    for load in 1..=MAX_LOADS {
        progress("Starting Ares");
        // The apply may already begin the load.
        let started = now_secs();
        crate::admin::apply_config(state, id).await?;
        progress("Loading the model");
        let loaded = wait_loaded(state, id).await?;
        let Some(config) = state.store.snapshot().config(id).cloned() else {
            anyhow::bail!("the configuration '{id}' was deleted meanwhile");
        };
        let context = config_number(&config, "context");
        let next = match &loaded {
            Err(reason) => {
                why = "Ares had no room for more";
                match shorter_context(context, reason) {
                    Some(next) if load < MAX_LOADS => next,
                    _ => anyhow::bail!("{}", explain(reason)),
                }
            }
            Ok(()) => {
                let lost = lost_its_drafter(state, &config, started).await;
                // A context the user set is theirs: they are told instead.
                let next = context.map(|n| n / 8 * 7 / 1024 * 1024);
                match next.filter(|n| picked && *n >= MIN_USEFUL_CONTEXT) {
                    Some(next) if lost && load < MAX_LOADS => {
                        longest.get_or_insert((config.clone(), why));
                        why = "with more, Ares leaves the drafter out and writes much slower";
                        next
                    }
                    _ => match longest.filter(|_| lost) {
                        Some((config, why)) => {
                            progress("Putting the longer context back");
                            return put_back(state, first, config, why).await;
                        }
                        None => {
                            let drafter = match (lost, picked) {
                                (false, _) => "",
                                (true, false) => LOST_BUT_THEIRS,
                                (true, true) => LOST,
                            };
                            return Ok(done_text(first, context, why, drafter));
                        }
                    },
                }
            }
        };
        progress(&format!("Trying a context of {} tokens", tokens(next)));
        shorten(state, config, next)?;
    }
    unreachable!("the last load returns or fails")
}

/// What a setup says of a drafter Ares left out beside the user's own context.
const LOST_BUT_THEIRS: &str = " Ares left the drafter out, as it has no room beside this context: replies are written much slower. A shorter context brings it back.";
/// The same where shorter contexts did not bring it back.
const LOST: &str = " Ares has no room for the drafter on this computer, so replies are written slower than they could be.";

/// No context tried left the drafter its room: runs the longest one that
/// loaded again, as a shorter one costs context and gains nothing.
async fn put_back(
    state: &AppState,
    first: Option<u64>,
    config: Config,
    why: &str,
) -> Result<String> {
    let (id, context) = (config.id.clone(), config_number(&config, "context"));
    save(state, config, "context put back")?;
    crate::admin::apply_config(state, &id).await?;
    if let Err(reason) = wait_loaded(state, &id).await? {
        anyhow::bail!("{}", explain(&reason));
    }
    Ok(done_text(first, context, why, LOST))
}

fn done_text(first: Option<u64>, context: Option<u64>, why: &str, drafter: &str) -> String {
    let mut text = String::from("The model is loaded.");
    if let Some(now) = context.filter(|_| first != context) {
        text.push_str(&format!(
            " Its context is {} tokens{}: {why}.",
            tokens(now),
            first.map_or(String::new(), |n| format!(" instead of {}", tokens(n)))
        ));
    }
    text.push_str(drafter);
    text
}

/// Whether the context of `id` is the one Easy-Ares recommended for it.
fn recommended_context(state: &AppState, id: &str) -> bool {
    let data = state.store.snapshot();
    data.config(id).is_some_and(|c| {
        c.recommended.as_ref().is_some_and(|r| {
            r.options.contains_key("context")
                && r.options.get("context") == c.options.get("context")
        })
    })
}

/// Whether the load begun at `started` runs without the drafter the
/// configuration asks for: Ares leaves it out without an error when the
/// context takes its room, and only its plan in the log says so.
async fn lost_its_drafter(state: &AppState, config: &Config, started: u64) -> bool {
    let data = state.store.snapshot();
    let base = (!data.ares.working_dir.trim().is_empty())
        .then(|| std::path::PathBuf::from(&data.ares.working_dir));
    let model = crate::util::expand_path(&config.model, base.as_deref());
    // Ares logs its plan just before it reports the model loaded, but the log
    // is read on its own time.
    let mut plan = None;
    for _ in 0..30 {
        plan = state
            .memory
            .get(&model.to_string_lossy())
            .filter(|load| load.measured_at >= started);
        if plan.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if !plan.is_some_and(|load| load.mtp == Some(false) && !load.dflash) {
        return false;
    }
    let options = config.options.clone();
    tokio::task::spawn_blocking(move || {
        crate::memory::model_facts(&model)
            .is_ok_and(|facts| asks_for_drafter(&options, facts.mtp_bytes > 0, facts.is_moe()))
    })
    .await
    .unwrap_or(false)
}

/// Whether a configuration drafts with a model drafter (its MTP block, a
/// DFlash drafter, a file). With `drafters` unset Ares drafts with everything
/// a 27B has; a mixture drafts only with a drafter named here. `mtp` names the
/// block in the model file, so it is no drafter where the file has none.
fn asks_for_drafter(options: &BTreeMap<String, Value>, has_mtp: bool, moe: bool) -> bool {
    let names_one = |item: &str| match item.trim() {
        "" | "none" => false,
        "mtp" => has_mtp,
        _ => true,
    };
    match options.get("drafters") {
        None | Some(Value::Null) => has_mtp && !moe,
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).any(names_one),
        Some(Value::String(s)) => s.split(',').any(names_one),
        Some(_) => true,
    }
}

fn context_of(state: &AppState, id: &str) -> Option<u64> {
    let data = state.store.snapshot();
    config_number(data.config(id)?, "context")
}

/// Waits until Ares has loaded `id`: the inner error is Ares' reason why it
/// could not.
async fn wait_loaded(state: &AppState, id: &str) -> Result<Result<(), String>> {
    let client = AresClient::from_settings(&state.store.snapshot());
    let deadline = Instant::now() + LOAD_TIMEOUT;
    let mut pid = state.supervisor.state().pid;
    let mut crashes = 0;
    loop {
        match client.model_status(id).await {
            Some((status, _)) if status == "loaded" => return Ok(Ok(())),
            Some((status, reason)) if status == "failed" => {
                return Ok(Err(reason.unwrap_or_else(|| {
                    "Ares gave no reason; the logs may have it".into()
                })));
            }
            // Not asked for, or taken out again.
            Some((status, _)) if status == "unloaded" => {
                if let Err(error) = client.load(id).await
                    && state.supervisor.state().pid == pid
                    && pid.is_some()
                    && client.health().await
                {
                    return Err(error);
                }
            }
            _ => {}
        }
        let process = state.supervisor.state();
        if process.pid != pid {
            crashes += u32::from(pid.is_some());
            pid = process.pid;
            if crashes >= MAX_CRASHES {
                let why = process.last_error.unwrap_or_default();
                let _ = state.supervisor.stop().await;
                anyhow::bail!(
                    "Ares stopped by itself {crashes} times while loading this model, so it is left stopped. The model may be too large for this computer's memory, or its file damaged; the logs have Ares' last words. {why}"
                );
            }
        }
        if !process.desired {
            anyhow::bail!(
                "Ares stopped while the model was loading{}",
                process
                    .last_error
                    .map(|e| format!(": {e}"))
                    .unwrap_or_default()
            );
        }
        if Instant::now() >= deadline {
            anyhow::bail!(
                "the model did not load within {} minutes",
                LOAD_TIMEOUT.as_secs() / 60
            );
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Saves the configuration with a shorter context. A reply limit that no
/// longer leaves the prompt its room is cut to the recommended quarter.
fn shorten(state: &AppState, mut config: Config, context: u64) -> Result<()> {
    if state.history.revisions(&config.id).is_empty() {
        state.history.record("saved", &config)?;
    }
    config.options.insert("context".into(), json!(context));
    if config_number(&config, "max-tokens").is_some_and(|n| n > context / 2) {
        let limit = (context / 4) / 1024 * 1024;
        config.options.insert("max-tokens".into(), json!(limit));
    }
    save(state, config, "shortened to fit")
}

fn save(state: &AppState, mut config: Config, action: &str) -> Result<()> {
    config.updated_at = now_secs();
    state.store.update(|data| {
        if let Some(slot) = data.configs.iter_mut().find(|c| c.id == config.id) {
            *slot = config.clone();
        }
        Ok(())
    })?;
    state.history.record(action, &config)?;
    state
        .events
        .send("configs", json!({ "changed": config.id }));
    Ok(())
}

/// The context to try after Ares had no room for `context`: what it says it
/// holds less a twentieth, or half without a figure. None when a shorter one
/// cannot help or leaves too little to use.
fn shorter_context(context: Option<u64>, reason: &str) -> Option<u64> {
    if !context_can_help(reason) {
        return None;
    }
    let held = held_tokens(reason);
    let next = match (held, context) {
        (Some(held), Some(context)) if held < context => held * 95 / 100,
        (Some(held), None) => held * 95 / 100,
        (_, Some(context)) => context / 2,
        (None, None) => return None,
    };
    let next = next / 1024 * 1024;
    (next >= MIN_USEFUL_CONTEXT).then_some(next)
}

/// Ares' reason with what to do about it.
fn explain(reason: &str) -> String {
    let about_room = context_can_help(reason)
        || ["no room", "a plan may take ", "MiB to give", "not fit"]
            .iter()
            .any(|words| reason.contains(words));
    if about_room {
        format!(
            "This model is too large for this computer. Choose a smaller quantization of it, or a smaller model. Ares said: {reason}"
        )
    } else {
        format!("Ares could not load the model: {reason}")
    }
}

/// Ares' own figure on a context that did not fit: "hold about N tokens".
fn held_tokens(error: &str) -> Option<u64> {
    let (_, rest) = error.split_once("hold about ")?;
    rest.chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .ok()
}

/// Whether a shorter context could make a failed load fit. Not when Ares
/// says the model alone takes more than the plan may (`the model takes X
/// GiB` against `a plan may take Y GiB`), nor when the dense weights alone
/// are more than the devices give, nor for errors that are not about room
/// (a file that cannot be opened, a drafter of another model).
fn context_can_help(error: &str) -> bool {
    let number_after = |key: &str| -> Option<f64> {
        let (_, rest) = error.split_once(key)?;
        rest.chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect::<String>()
            .parse()
            .ok()
    };
    if let (Some(model), Some(plan)) = (
        number_after("the model takes "),
        number_after("a plan may take "),
    ) {
        return model < plan;
    }
    if let (Some(weights), Some(give)) = (number_after("("), number_after("with "))
        && error.contains("MiB of weights")
        && error.contains("MiB to give")
    {
        return weights < give;
    }
    error.contains("context")
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELD: &str = "--context 131072: the devices hold about 84500 tokens of context for 1 sequence with this plan";
    const INDEXER: &str = "--context 262144: the devices have no room for the indexer's keys of so many tokens next to the experts' slots; name a smaller context";
    const MODEL: &str = "the model failed to load: the devices have no room for sequence state next to the model (by estimate: a plan may take 3.40 GiB of device 0 and the model takes 6.91 GiB); name fewer sequences";
    const DRAFTER: &str =
        "--drafters /m/mtp.gguf: a file of architecture 'qwen35' is no drafter of this model";

    #[test]
    fn only_errors_a_shorter_context_helps_shorten_it() {
        // Real Ares messages (2026-11-30).
        let weights = "the model failed to load: the model cannot be set up: the dense parts of the model (4195 MiB of weights, and state, K/V for 8192 cells and scratch) do not fit on 1 device(s) with 3408 MiB to give";
        let kv = "the model failed to load: the model cannot be set up: the dense parts of the model (4195 MiB of weights, and state, K/V for 65536 cells and scratch) do not fit on 1 device(s) with 5408 MiB to give";
        let state = "the model failed to load: the devices have no room for sequence state next to the model (by estimate: a plan may take 9.40 GiB of device 0 and the model takes 9.02 GiB); name fewer sequences";
        for helps in [kv, state, HELD, INDEXER] {
            assert!(context_can_help(helps), "{helps}");
        }
        for not in [weights, MODEL, DRAFTER] {
            assert!(!context_can_help(not), "{not}");
        }
    }

    #[test]
    fn a_context_without_room_is_shortened_to_what_ares_holds() {
        // Ares' own figure, a twentieth less.
        assert_eq!(shorter_context(Some(131_072), HELD), Some(79_872));
        assert_eq!(shorter_context(None, HELD), Some(79_872));
        // Its figure is an estimate: at or above what just failed, halve.
        assert_eq!(shorter_context(Some(84_000), HELD), Some(41_984));
        // No figure: half.
        assert_eq!(shorter_context(Some(262_144), INDEXER), Some(131_072));
        assert_eq!(shorter_context(None, INDEXER), None);
        // Too little to use, or nothing a context changes.
        assert_eq!(shorter_context(Some(12_288), INDEXER), None);
        let none = HELD.replace("84500", "0");
        assert_eq!(shorter_context(Some(131_072), &none), None);
        assert_eq!(shorter_context(Some(131_072), MODEL), None);
        assert_eq!(shorter_context(Some(131_072), DRAFTER), None);
    }

    #[test]
    fn a_drafter_is_missed_only_when_asked_for() {
        let with = |drafters: Value| BTreeMap::from([("drafters".to_owned(), drafters)]);
        assert!(asks_for_drafter(&with(json!(["mtp"])), true, false));
        assert!(!asks_for_drafter(&with(json!(["mtp"])), false, false));
        assert!(!asks_for_drafter(&with(json!(["none"])), true, false));
        assert!(asks_for_drafter(&with(json!(["/m/d.gguf"])), false, true));
        // Unset: a dense model drafts with its block, a mixture does not.
        assert!(asks_for_drafter(&BTreeMap::new(), true, false));
        assert!(!asks_for_drafter(&BTreeMap::new(), true, true));
    }

    #[test]
    fn a_failed_setup_says_what_to_do() {
        assert!(explain(MODEL).contains("smaller quantization"));
        assert!(explain(HELD).contains("Ares said"));
        assert!(!explain(DRAFTER).contains("too large"), "not about room");
    }
}
