//! Curated stable-diffusion.cpp bundle workflow for Discover.
//!
//! The daemon owns the catalog, license consent store, and download queue; this
//! module mirrors Electron's variant resolution and keeps the small amount of
//! form/dialog state the GPUI Discover page needs.

use std::collections::{BTreeMap, HashSet};

use serde_json::{Value, json};

use super::requests;
use super::*;

pub(crate) const CATALOG: &str = "/api/v1/models/sdcpp/catalog";
pub(crate) const CONSENT: &str = "/api/v1/models/sdcpp/consent";
pub(crate) const INSTALL_QUEUE: &str = "/api/v1/models/sdcpp/install/queue";
pub(crate) const ASSEMBLE: &str = "/api/v1/models/sdcpp/assemble";
pub(crate) const BUNDLES: &str = "/api/v1/models/sdcpp/bundles";

/// One queued network operation for the stable-diffusion.cpp workflow.
#[derive(Clone)]
pub(crate) enum Operation {
    Catalog,
    Install {
        bundle: Value,
        choices: BTreeMap<usize, String>,
    },
    ConsentAndInstall {
        bundle: Value,
        choices: BTreeMap<usize, String>,
        hf_token_source: String,
    },
    Assemble {
        repo_id: String,
        path: String,
        modality: Option<String>,
    },
    Save {
        bundle: Value,
        install: bool,
        hf_token_source: String,
    },
    Delete {
        id: String,
    },
}

pub(crate) struct ProposalComponent {
    pub(crate) repo_id: Entity<InputState>,
    pub(crate) path: Entity<InputState>,
}

pub(crate) struct Proposal {
    pub(crate) bundle: Value,
    pub(crate) architecture_label: Option<String>,
    pub(crate) variant: Option<String>,
    pub(crate) detected_by: String,
    pub(crate) warnings: Vec<String>,
    pub(crate) inputs: Vec<ProposalComponent>,
}

pub(crate) struct State {
    pub(crate) bundles: Vec<Value>,
    pub(crate) catalog_loaded: bool,
    pub(crate) catalog_loading: bool,
    pub(crate) catalog_error: Option<String>,
    pub(crate) hardware: Value,
    pub(crate) show_all: bool,
    /// Chosen variant label per bundle id and component index.
    pub(crate) choices: BTreeMap<String, BTreeMap<usize, String>>,
    pub(crate) pending_choices: BTreeMap<usize, String>,
    pub(crate) consent_bundle: Option<Value>,
    pub(crate) accepting_consent: bool,
    pub(crate) installing: Option<String>,
    pub(crate) action_error: Option<String>,
    pub(crate) assembling: bool,
    pub(crate) saving: bool,
    pub(crate) assemble_repo: Entity<InputState>,
    pub(crate) assemble_path: Entity<InputState>,
    pub(crate) assemble_modality: Option<&'static str>,
    pub(crate) proposal: Option<Proposal>,
    pub(crate) confirm_delete: Option<String>,
}

impl State {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Desktop>) -> Self {
        let assemble_repo = cx.new(|cx| {
            InputState::new(window, cx).placeholder("city96/FLUX.1-dev-gguf")
        });
        cx.subscribe(&assemble_repo, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        let assemble_path =
            cx.new(|cx| InputState::new(window, cx).placeholder("flux1-dev-Q4_K_S.gguf"));
        cx.subscribe(&assemble_path, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        Self {
            bundles: Vec::new(),
            catalog_loaded: false,
            catalog_loading: false,
            catalog_error: None,
            hardware: Value::Null,
            show_all: false,
            choices: BTreeMap::new(),
            pending_choices: BTreeMap::new(),
            consent_bundle: None,
            accepting_consent: false,
            installing: None,
            action_error: None,
            assembling: false,
            saving: false,
            assemble_repo,
            assemble_path,
            assemble_modality: None,
            proposal: None,
            confirm_delete: None,
        }
    }

    fn set_catalog(&mut self, event: &Value) {
        if let Some(bundles) = event["bundles"].as_array() {
            self.bundles = bundles.clone();
            self.catalog_loaded = true;
            let ids: HashSet<&str> = self
                .bundles
                .iter()
                .filter_map(|bundle| bundle["id"].as_str())
                .collect();
            self.choices
                .retain(|id, _| ids.contains(id.as_str()));
            if self
                .confirm_delete
                .as_deref()
                .is_some_and(|id| !ids.contains(id))
            {
                self.confirm_delete = None;
            }
        }
        if !event["hardware"].is_null() {
            self.hardware = event["hardware"].clone();
        }
    }

    fn mark_consent_accepted(&mut self, bundle_id: &str) {
        for bundle in &mut self.bundles {
            if bundle["id"].as_str() != Some(bundle_id) {
                continue;
            }
            if let Some(consent) = bundle.get_mut("consent").and_then(Value::as_object_mut) {
                consent.insert("accepted".into(), Value::Bool(true));
            }
        }
    }

    fn open_proposal(
        &mut self,
        response: &Value,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        let bundle = response["bundle"].clone();
        if !bundle.is_object() {
            self.action_error = Some("The host returned an empty bundle proposal.".into());
            return;
        }
        let mut inputs = Vec::new();
        for component in bundle["components"].as_array().into_iter().flatten() {
            let repo_id = cx.new(|cx| InputState::new(window, cx).placeholder("owner/repo"));
            repo_id.update(cx, |input, cx| {
                input.set_value(
                    component["repo_id"].as_str().unwrap_or_default().to_owned(),
                    window,
                    cx,
                )
            });
            let path = cx.new(|cx| InputState::new(window, cx).placeholder("Path in repository"));
            path.update(cx, |input, cx| {
                input.set_value(
                    component["path"].as_str().unwrap_or_default().to_owned(),
                    window,
                    cx,
                )
            });
            inputs.push(ProposalComponent { repo_id, path });
        }
        self.proposal = Some(Proposal {
            bundle,
            architecture_label: response["architecture_label"]
                .as_str()
                .map(str::to_owned),
            variant: response["variant"].as_str().map(str::to_owned),
            detected_by: response["detected_by"].as_str().unwrap_or_default().to_owned(),
            warnings: response["warnings"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            inputs,
        });
    }

    fn proposal_bundle(&self, cx: &App) -> Option<Value> {
        let proposal = self.proposal.as_ref()?;
        let mut bundle = proposal.bundle.clone();
        let mut components = bundle["components"].as_array().cloned().unwrap_or_default();
        for (index, inputs) in proposal.inputs.iter().enumerate() {
            if let Some(component) = components
                .get_mut(index)
                .and_then(Value::as_object_mut)
            {
                component.insert(
                    "repo_id".into(),
                    json!(inputs.repo_id.read(cx).value().to_owned()),
                );
                component.insert(
                    "path".into(),
                    json!(inputs.path.read(cx).value().to_owned()),
                );
            }
        }
        bundle["components"] = json!(components);
        Some(bundle)
    }

    /// Apply an outcome emitted by `requests::Edit::Sdcpp`.
    pub(crate) fn apply(
        &mut self,
        event: &Value,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        let message = event["message"].as_str().map(str::to_owned);
        match event["outcome"].as_str().unwrap_or_default() {
            "catalog" => {
                self.catalog_loading = false;
                self.catalog_error = None;
                self.action_error = None;
                self.set_catalog(event);
            }
            "catalog_error" => {
                self.catalog_loading = false;
                self.catalog_error = message;
            }
            "proposal" => {
                self.assembling = false;
                self.action_error = None;
                self.open_proposal(&event["response"], window, cx);
            }
            "install_queued" => {
                self.installing = None;
                self.accepting_consent = false;
                if let Some(id) = event["accepted_bundle_id"].as_str() {
                    self.mark_consent_accepted(id);
                }
                self.consent_bundle = None;
                self.pending_choices.clear();
                self.action_error = None;
            }
            "install_error" => {
                self.installing = None;
                self.accepting_consent = false;
                if let Some(id) = event["accepted_bundle_id"].as_str() {
                    self.mark_consent_accepted(id);
                    self.consent_bundle = None;
                    self.pending_choices.clear();
                }
                self.action_error = message;
            }
            "operation_error" => {
                match event["context"].as_str().unwrap_or_default() {
                    "assemble" => self.assembling = false,
                    "save" => self.saving = false,
                    "consent" => self.accepting_consent = false,
                    "install" => self.installing = None,
                    _ => {}
                }
                self.action_error = message;
            }
            "saved" => {
                self.saving = false;
                if event.get("bundles").is_some() {
                    self.set_catalog(event);
                }
                self.proposal = None;
                self.assemble_modality = None;
                self.assemble_repo
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.assemble_path
                    .update(cx, |input, cx| input.set_value("", window, cx));
                if let Some(bundle) = event.get("consent_bundle").filter(|value| value.is_object())
                {
                    self.pending_choices.clear();
                    self.consent_bundle = Some(bundle.clone());
                }
                self.action_error = event["install_error"]
                    .as_str()
                    .map(|error| format!("Bundle saved, but install failed: {error}"));
            }
            "deleted" => {
                if event.get("bundles").is_some() {
                    self.set_catalog(event);
                }
                self.confirm_delete = None;
                self.action_error = None;
            }
            _ => {}
        }
    }

    fn choose_variant(&mut self, bundle: &Value, index: usize, label: String) {
        let bundle_id = bundle_id(bundle);
        let chosen = self.choices.entry(bundle_id).or_default();
        let component = bundle["components"]
            .as_array()
            .and_then(|components| components.get(index));
        let Some(component) = component else {
            return;
        };
        let current = selected_label(component, chosen.get(&index).map(String::as_str));
        if current == label {
            return;
        }
        chosen.insert(index, label);
    }
}

pub(crate) fn bundle_id(bundle: &Value) -> String {
    bundle["id"].as_str().unwrap_or_default().to_owned()
}

pub(crate) fn bundle_label(bundle: &Value) -> String {
    bundle["label"].as_str().unwrap_or_default().to_owned()
}

fn variant_for<'a>(component: &'a Value, label: &str) -> Option<&'a Value> {
    component["variants"]
        .as_array()?
        .iter()
        .find(|variant| variant["label"].as_str() == Some(label))
}

/// The label shown as selected for a component: the explicit choice first,
/// otherwise the variant whose path is the component's default.
pub(crate) fn selected_label(component: &Value, choice: Option<&str>) -> String {
    if let Some(label) = choice {
        return label.to_owned();
    }
    let options = component["variants"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let path = component["path"].as_str().unwrap_or_default();
    options
        .iter()
        .find(|variant| variant["path"].as_str() == Some(path))
        .and_then(|variant| variant["label"].as_str())
        .map(str::to_owned)
        .unwrap_or_default()
}

fn slugify(picked: &[String]) -> String {
    let mut slug = String::new();
    for ch in picked.join("-").to_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            slug.push(ch);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    slug
}

/// Resolve chosen component variants into a concrete bundle to install.
///
/// Mirrors Electron's `resolveBundleVariants`: a chosen non-in-place size
/// becomes its own install (id and key gain the chosen labels); in-place
/// switches keep the shared install directory and id.
pub(crate) fn resolve_bundle(bundle: &Value, choices: &BTreeMap<usize, String>) -> Value {
    let mut picked = Vec::new();
    let mut components = bundle["components"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    for (index, component) in components.iter_mut().enumerate() {
        let Some(wanted) = choices.get(&index) else {
            continue;
        };
        let Some(variant) = variant_for(component, wanted).cloned() else {
            continue;
        };
        if variant["in_place"].as_bool() != Some(true) {
            picked.push(wanted.clone());
        }
        if let Some(obj) = component.as_object_mut() {
            if let Some(repo_id) = variant["repo_id"].as_str().filter(|repo| !repo.is_empty()) {
                obj.insert("repo_id".into(), json!(repo_id));
            }
            if let Some(flag) = variant.get("flag").filter(|flag| !flag.is_null()) {
                obj.insert("flag".into(), flag.clone());
            }
            if let Some(path) = variant.get("path") {
                obj.insert("path".into(), path.clone());
            }
            if let Some(bytes) = variant.get("approx_bytes").filter(|bytes| !bytes.is_null()) {
                obj.insert("approx_bytes".into(), bytes.clone());
            }
        }
    }
    let mut resolved = bundle.clone();
    resolved["components"] = json!(components);
    if !picked.is_empty() {
        let slug = slugify(&picked);
        let id = bundle_id(bundle);
        let key = bundle["key"].as_str().unwrap_or_default();
        resolved["id"] = json!(format!("{id}-{slug}"));
        resolved["key"] = json!(format!("{key}-{slug}"));
    }
    resolved
}

/// Body for `POST /api/v1/models/sdcpp/install/queue`.
///
/// Once any size choice was made the full resolved bundle travels inline,
/// including in-place switches that keep the shared id, so the daemon does not
/// fall back to the default files.
pub(crate) fn queue_target(bundle: &Value, choices: &BTreeMap<usize, String>) -> anyhow::Result<Value> {
    if choices.is_empty() {
        let id = bundle_id(bundle);
        anyhow::ensure!(!id.is_empty(), "bundle is missing an id");
        Ok(json!({ "id": id }))
    } else {
        let resolved = resolve_bundle(bundle, choices);
        anyhow::ensure!(resolved.is_object(), "bundle is not an object");
        Ok(json!({ "bundle": resolved }))
    }
}

pub(crate) fn consent_body(bundle: &Value) -> anyhow::Result<Value> {
    let id = bundle_id(bundle);
    anyhow::ensure!(!id.is_empty(), "bundle is missing an id");
    Ok(json!({ "bundle_id": id }))
}

pub(crate) fn assemble_body(
    repo_id: &str,
    path: &str,
    modality: Option<&str>,
) -> anyhow::Result<Value> {
    let repo_id = repo_id.trim();
    let path = path.trim();
    anyhow::ensure!(!repo_id.is_empty(), "Enter a Hugging Face repository.");
    anyhow::ensure!(!path.is_empty(), "Enter a file path in the repository.");
    let mut body = json!({ "repo_id": repo_id, "path": path });
    if let Some(modality) = modality.filter(|value| !value.is_empty()) {
        anyhow::ensure!(
            matches!(modality, "image" | "video"),
            "Modality must be image or video."
        );
        body["modality"] = json!(modality);
    }
    Ok(body)
}

pub(crate) fn requires_license(bundle: &Value) -> bool {
    bundle["requires_license_acceptance"] == true
}

pub(crate) fn consent_accepted(bundle: &Value) -> bool {
    bundle["consent"]["accepted"] == true
}

/// A licensed bundle whose agreement has not been accepted yet.
pub(crate) fn license_required(bundle: &Value) -> bool {
    requires_license(bundle) && !consent_accepted(bundle)
}

/// A gated bundle cannot install without an HF token from a store or env.
pub(crate) fn gated_blocked(bundle: &Value, hf_token_source: &str) -> bool {
    bundle["gated"] == true && hf_token_source == "none"
}

pub(crate) fn shortlisted(bundle: &Value) -> bool {
    bundle["featured"] == true
        || bundle["origin"].as_str() == Some("custom")
        || bundle["installed"] == true
}

pub(crate) fn visible_bundles(bundles: &[Value], show_all: bool) -> Vec<Value> {
    let featured: Vec<Value> = bundles
        .iter()
        .filter(|bundle| shortlisted(bundle))
        .cloned()
        .collect();
    if show_all || featured.is_empty() {
        bundles.to_vec()
    } else {
        featured
    }
}

pub(crate) fn hidden_bundle_count(bundles: &[Value]) -> usize {
    let featured = bundles.iter().filter(|bundle| shortlisted(bundle)).count();
    if featured == 0 {
        0
    } else {
        bundles.len().saturating_sub(featured)
    }
}

pub(crate) fn component_has_in_place_choice(
    bundle: &Value,
    choices: &BTreeMap<usize, String>,
) -> bool {
    choices.iter().any(|(index, label)| {
        bundle["components"]
            .as_array()
            .and_then(|components| components.get(*index))
            .and_then(|component| variant_for(component, label))
            .is_some_and(|variant| variant["in_place"].as_bool() == Some(true))
    })
}

pub(crate) fn bundle_installed(
    bundle: &Value,
    resolved: &Value,
    choices: &BTreeMap<usize, String>,
    installed_model_ids: &HashSet<String>,
) -> bool {
    if component_has_in_place_choice(bundle, choices) {
        return false;
    }
    if choices.is_empty() {
        return bundle["installed"] == true;
    }
    resolved["model_id"]
        .as_str()
        .is_some_and(|model_id| installed_model_ids.contains(model_id))
}

pub(crate) fn bundle_bytes(resolved: &Value) -> u64 {
    resolved["components"]
        .as_array()
        .into_iter()
        .flatten()
        .fold(0_u64, |total, component| {
            total.saturating_add(component["approx_bytes"].as_u64().unwrap_or_default())
        })
}

fn active_sdcpp_job(jobs: &[Value], repos: &[String]) -> bool {
    jobs.iter().any(|job| {
        job["kind"].as_str() == Some("sdcpp-bundle")
            && job["repo_id"]
                .as_str()
                .is_some_and(|repo| repos.iter().any(|candidate| candidate == repo))
            && matches!(
                job["status"].as_str(),
                Some("pending" | "downloading")
            )
    })
}

pub(crate) fn bundle_queued(resolved: &Value, jobs: &[Value]) -> bool {
    let repos: Vec<String> = resolved["components"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|component| component["repo_id"].as_str().map(str::to_owned))
        .collect();
    active_sdcpp_job(jobs, &repos)
}

impl Desktop {
    pub(crate) fn sdcpp_refresh_catalog(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.sdcpp.catalog_loading {
            return;
        }
        self.sdcpp.catalog_loading = true;
        self.sdcpp.catalog_error = None;
        self.start(Job::Work(A::ModelManage(requests::Edit::Sdcpp(
            Operation::Catalog,
        ))));
        cx.notify();
    }

    fn sdcpp_install(
        &mut self,
        bundle: Value,
        choices: BTreeMap<usize, String>,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        if gated_blocked(&bundle, &self.manage.hf_token_source) {
            self.sdcpp.action_error = Some(format!(
                "{} includes a file from a gated repository. Accept its terms on Hugging Face and save an access token above first.",
                bundle_label(&bundle)
            ));
            cx.notify();
            return;
        }
        if license_required(&bundle) {
            self.sdcpp.pending_choices = choices;
            self.sdcpp.consent_bundle = Some(bundle);
            cx.notify();
            return;
        }
        let id = bundle_id(&bundle);
        self.sdcpp.action_error = None;
        self.sdcpp.installing = Some(id);
        self.start(Job::Work(A::ModelManage(requests::Edit::Sdcpp(
            Operation::Install { bundle, choices },
        ))));
        cx.notify();
    }

    fn sdcpp_agree_and_install(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.sdcpp.accepting_consent {
            return;
        }
        let Some(bundle) = self.sdcpp.consent_bundle.clone() else {
            return;
        };
        if gated_blocked(&bundle, &self.manage.hf_token_source) {
            self.sdcpp.consent_bundle = None;
            self.sdcpp.pending_choices.clear();
            self.sdcpp.action_error = Some(format!(
                "{} includes a file from a gated repository. Accept its terms on Hugging Face and save an access token above first.",
                bundle_label(&bundle)
            ));
            cx.notify();
            return;
        }
        let choices = self.sdcpp.pending_choices.clone();
        self.sdcpp.accepting_consent = true;
        self.sdcpp.action_error = None;
        self.start(Job::Work(A::ModelManage(requests::Edit::Sdcpp(
            Operation::ConsentAndInstall {
                bundle,
                choices,
                hf_token_source: self.manage.hf_token_source.clone(),
            },
        ))));
        cx.notify();
    }

    fn sdcpp_assemble(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.sdcpp.assembling {
            return;
        }
        let repo_id = self.sdcpp.assemble_repo.read(cx).value().trim().to_owned();
        let path = self.sdcpp.assemble_path.read(cx).value().trim().to_owned();
        if repo_id.is_empty() || path.is_empty() {
            return;
        }
        self.sdcpp.assembling = true;
        self.sdcpp.action_error = None;
        self.sdcpp.proposal = None;
        self.start(Job::Work(A::ModelManage(requests::Edit::Sdcpp(
            Operation::Assemble {
                repo_id,
                path,
                modality: self.sdcpp.assemble_modality.map(str::to_owned),
            },
        ))));
        cx.notify();
    }

    fn sdcpp_save_proposal(&mut self, install: bool, cx: &mut Context<Self>) {
        if self.busy || self.sdcpp.saving {
            return;
        }
        let Some(bundle) = self.sdcpp.proposal_bundle(cx) else {
            return;
        };
        self.sdcpp.saving = true;
        self.sdcpp.action_error = None;
        self.start(Job::Work(A::ModelManage(requests::Edit::Sdcpp(
            Operation::Save {
                bundle,
                install,
                hf_token_source: self.manage.hf_token_source.clone(),
            },
        ))));
        cx.notify();
    }

    fn sdcpp_delete_bundle(&mut self, id: String, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.sdcpp.action_error = None;
        self.start(Job::Work(A::ModelManage(requests::Edit::Sdcpp(
            Operation::Delete { id },
        ))));
        cx.notify();
    }

    pub(super) fn sdcpp_panel(&self, cx: &Context<Self>) -> Div {
        let state = &self.sdcpp;
        let mut panel = column().gap_2();
        if let Some(bundle) = &state.consent_bundle {
            panel = panel.child(self.sdcpp_consent_card(bundle, cx));
        }
        if let Some(error) = &state.action_error {
            panel = panel.child(crate::ember::notice_kind(
                error.clone(),
                crate::ember::NoticeKind::Error,
                cx,
            ));
        }
        panel = panel.child(self.sdcpp_assemble_card(cx));
        if let Some(proposal) = &state.proposal {
            panel = panel.child(self.sdcpp_proposal_card(proposal, cx));
        }
        panel.child(self.sdcpp_catalog_panel(cx))
    }

    fn sdcpp_consent_card(&self, bundle: &Value, cx: &Context<Self>) -> Div {
        let label = bundle_label(bundle);
        let consent = &bundle["consent"];
        let license_id = consent["id"]
            .as_str()
            .filter(|value| !value.is_empty())
            .or_else(|| bundle["license"].as_str())
            .unwrap_or("this license");
        let summary = consent["summary"]
            .as_str()
            .or_else(|| bundle["license_summary"].as_str())
            .unwrap_or_default();
        let url = consent["url"]
            .as_str()
            .or_else(|| bundle["license_url"].as_str())
            .unwrap_or_default();
        let accepting = self.sdcpp.accepting_consent || self.busy;
        let mut card_div = card(cx, radius::CARD)
            .p(px(space::MD))
            .flex()
            .flex_col()
            .gap_2()
            .bg(cx.theme().warning.opacity(0.08))
            .border_color(cx.theme().warning.opacity(0.42))
            .child(
                row()
                    .gap_2()
                    .items_center()
                    .child(
                        Icon::new(Glyph::ShieldAlert)
                            .small()
                            .text_color(cx.theme().warning),
                    )
                    .child(heading("License required")),
            )
            .child(
                div().child(format!(
                    "{label} must be accepted before it can be installed."
                )),
            )
            .child(div().child(format!(
                "This model is released under the {license_id}."
            )));
        if !summary.trim().is_empty() {
            card_div = card_div.child(hint(summary, cx));
        }
        card_div = card_div
            .child(hint(
                "You are responsible for making sure you are allowed to use it. The agreement limits where it may be used. Read the full terms before agreeing.",
                cx,
            ));
        if !url.trim().is_empty() {
            let href = url.to_owned();
            card_div = card_div.child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .items_center()
                    .child(caption(format!("Read the full {license_id}"), cx))
                    .child(
                        control("sdcpp-open-license", "Open license", false, cx).on_click(
                            cx.listener(move |_, _, _, cx| {
                                cx.open_url(&href);
                            }),
                        ),
                    ),
            );
        }
        card_div.child(
            row()
                .gap_2()
                .flex_wrap()
                .child(
                    control("sdcpp-consent-decline", "Not now", false, cx)
                        .disabled(accepting)
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.sdcpp.consent_bundle = None;
                            v.sdcpp.pending_choices.clear();
                            cx.notify();
                        })),
                )
                .child(
                    control(
                        "sdcpp-consent-agree",
                        if self.sdcpp.accepting_consent {
                            "Saving…"
                        } else {
                            "I agree — install the model"
                        },
                        true,
                        cx,
                    )
                    .disabled(accepting)
                    .on_click(cx.listener(|v, _, _, cx| v.sdcpp_agree_and_install(cx))),
                ),
        )
    }

    fn sdcpp_assemble_card(&self, cx: &Context<Self>) -> Div {
        let busy = self.busy || self.sdcpp.assembling;
        let repo_value = self.sdcpp.assemble_repo.read(cx).value().to_owned();
        let path_value = self.sdcpp.assemble_path.read(cx).value().to_owned();
        let mut modality_row = row().gap_1().flex_wrap();
        for (label, value) in [
            ("Auto detect", None),
            ("Image", Some("image")),
            ("Video", Some("video")),
        ] {
            modality_row = modality_row.child(
                crate::ember::choice_button(
                    format!("sdcpp-modality-{label}"),
                    label,
                    self.sdcpp.assemble_modality == value,
                    cx,
                )
                .disabled(busy)
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.sdcpp.assemble_modality = value;
                    cx.notify();
                })),
            );
        }
        section_card(cx)
            .child(heading("Add any model from Hugging Face"))
            .child(caption(
                "Brazier adds the VAE and text encoders the checkpoint needs. Review the file list before installing.",
                cx,
            ))
            .child(ember_field_label("Repository", cx))
            .child(
                crate::ember::field(&self.sdcpp.assemble_repo, cx)
                    .aria_label("Model repository")
                    .disabled(busy),
            )
            .child(ember_field_label("File path in the repo", cx))
            .child(
                crate::ember::field(&self.sdcpp.assemble_path, cx)
                    .aria_label("File path in the repository")
                    .disabled(busy),
            )
            .child(ember_field_label("Modality", cx))
            .child(modality_row)
            .child(
                control(
                    "sdcpp-identify",
                    if self.sdcpp.assembling {
                        "Identifying…"
                    } else {
                        "Identify model"
                    },
                    true,
                    cx,
                )
                .disabled(
                    busy
                        || repo_value.trim().is_empty()
                        || path_value.trim().is_empty(),
                )
                .on_click(cx.listener(|v, _, _, cx| v.sdcpp_assemble(cx))),
            )
    }

    fn sdcpp_proposal_card(&self, proposal: &Proposal, cx: &Context<Self>) -> Div {
        let label = bundle_label(&proposal.bundle);
        let architecture = proposal
            .architecture_label
            .as_deref()
            .filter(|value| !value.is_empty())
            .unwrap_or("Unrecognized architecture");
        let mut meta = vec![architecture.to_owned()];
        if let Some(variant) = proposal.variant.as_deref().filter(|value| !value.is_empty()) {
            meta.push(variant.to_owned());
        }
        if !proposal.detected_by.is_empty() {
            meta.push(format!("detected by {}", proposal.detected_by));
        }
        let mut card_div = section_card(cx)
            .child(heading(label))
            .child(caption(meta.join(" · "), cx));
        for warning in &proposal.warnings {
            card_div = card_div.child(crate::ember::notice_kind(
                warning.clone(),
                crate::ember::NoticeKind::Warning,
                cx,
            ));
        }
        let components = proposal
            .bundle["components"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for (index, component) in components.iter().enumerate() {
            let role = component["role"].as_str().unwrap_or("File").to_owned();
            let flag = component["flag"]
                .as_str()
                .filter(|value| !value.is_empty())
                .map(|flag| format!("--{flag}"))
                .unwrap_or_else(|| "-m".to_owned());
            let mut row_div = column()
                .gap(px(space::XS))
                .child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .items_center()
                        .child(div().font_weight(FontWeight::MEDIUM).child(role))
                        .child(caption(flag, cx)),
                );
            if let Some(inputs) = proposal.inputs.get(index) {
                row_div = row_div
                    .child(
                        crate::ember::field(&inputs.repo_id, cx)
                            .aria_label("Component repository")
                            .disabled(self.busy || self.sdcpp.saving),
                    )
                    .child(
                        crate::ember::field(&inputs.path, cx)
                            .aria_label("Component file path")
                            .disabled(self.busy || self.sdcpp.saving),
                    );
            }
            card_div = card_div.child(row_div);
        }
        let saving = self.sdcpp.saving || self.busy;
        card_div.child(
            row()
                .gap_2()
                .flex_wrap()
                .child(
                    control("sdcpp-save-install", "Save and install", true, cx)
                        .disabled(saving)
                        .on_click(cx.listener(|v, _, _, cx| v.sdcpp_save_proposal(true, cx))),
                )
                .child(
                    control("sdcpp-save-later", "Save for later", false, cx)
                        .disabled(saving)
                        .on_click(cx.listener(|v, _, _, cx| v.sdcpp_save_proposal(false, cx))),
                )
                .child(
                    control("sdcpp-discard", "Discard", false, cx)
                        .disabled(saving)
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.sdcpp.proposal = None;
                            cx.notify();
                        })),
                ),
        )
    }

    fn sdcpp_catalog_panel(&self, cx: &Context<Self>) -> Div {
        let state = &self.sdcpp;
        let bundles = &state.bundles;
        let featured_count = bundles.iter().filter(|bundle| shortlisted(bundle)).count();
        let showing_all = state.show_all || featured_count == 0;
        let visible = visible_bundles(bundles, showing_all);
        let hidden = hidden_bundle_count(bundles);
        let header = column()
            .gap(px(space::XS))
            .child(heading(if showing_all {
                "Every preconfigured model · installs each required file"
            } else {
                "Recommended models · installs every required file"
            }))
            .child(caption(
                "Curated image and video bundles. Choosing a size downloads every file the model needs.",
                cx,
            ));
        let mut actions = row().gap_1().items_center();
        if state.catalog_loading {
            actions = actions.child(crate::ember::spinner(cx));
        }
        actions = actions.child(
            control("sdcpp-refresh", "Refresh", false, cx)
                .disabled(self.busy || state.catalog_loading)
                .on_click(cx.listener(|v, _, _, cx| v.sdcpp_refresh_catalog(cx))),
        );
        let hardware = if state.hardware.is_null() {
            &self.panel["hardware"]
        } else {
            &state.hardware
        };
        let installed_ids: HashSet<String> = self
            .models
            .iter()
            .filter_map(|model| model["id"].as_str().map(str::to_owned))
            .collect();
        let hardware_line = if hardware.is_null() {
            String::new()
        } else {
            let mut parts = Vec::new();
            if let (Some(os), Some(arch)) =
                (hardware["os"].as_str(), hardware["architecture"].as_str())
            {
                parts.push(format!("{os} · {arch}"));
            }
            if let Some(memory) = hardware["memory_bytes"].as_u64() {
                parts.push(format!("{} RAM", downloads::format_bytes(memory)));
            }
            if let Some(usable) = hardware["usable_model_memory_bytes"].as_u64() {
                parts.push(format!("{} usable for models", downloads::format_bytes(usable)));
            }
            if let Some(gpu) = hardware["gpu"].as_str().filter(|gpu| !gpu.is_empty()) {
                parts.push(gpu.to_owned());
            }
            if parts.is_empty() {
                String::new()
            } else {
                format!("Hardware · {}", parts.join(" · "))
            }
        };
        let mut catalog = section_card(cx)
            .child(
                row()
                    .justify_between()
                    .items_start()
                    .gap_2()
                    .child(header)
                    .child(actions),
            )
            .when(!hardware_line.is_empty(), |c| c.child(caption(hardware_line, cx)));
        if let Some(error) = &state.catalog_error {
            catalog = catalog.child(crate::ember::notice_kind(
                error.clone(),
                crate::ember::NoticeKind::Error,
                cx,
            ));
        }
        if state.catalog_loading && bundles.is_empty() {
            catalog = catalog.child(
                row()
                    .gap_2()
                    .items_center()
                    .child(crate::ember::spinner(cx))
                    .child(caption("Loading the model catalog…", cx)),
            );
        } else if bundles.is_empty() {
            catalog = catalog.child(crate::ember::empty_state(
                Glyph::Box,
                "No stable-diffusion.cpp bundles",
                "Refresh the catalog or assemble a model from Hugging Face above.",
                cx,
            ));
        }
        for bundle in &visible {
            catalog = catalog.child(self.sdcpp_bundle_card(
                bundle,
                hardware,
                &installed_ids,
                cx,
            ));
        }
        if hidden > 0 {
            catalog = catalog.child(
                control(
                    "sdcpp-show-all",
                    if showing_all {
                        "Show only the recommended models".to_owned()
                    } else {
                        format!("Show all {} preconfigured models", bundles.len())
                    },
                    false,
                    cx,
                )
                .on_click(cx.listener(|v, _, _, cx| {
                    v.sdcpp.show_all = !v.sdcpp.show_all;
                    cx.notify();
                })),
            );
        }
        catalog
    }

    fn sdcpp_bundle_card(
        &self,
        bundle: &Value,
        hardware: &Value,
        installed_ids: &HashSet<String>,
        cx: &Context<Self>,
    ) -> Div {
        let id = bundle_id(bundle);
        let label = bundle_label(bundle);
        let chosen = self.sdcpp.choices.get(&id).cloned().unwrap_or_default();
        let resolved = resolve_bundle(bundle, &chosen);
        let installed = bundle_installed(bundle, &resolved, &chosen, installed_ids);
        let queued = bundle_queued(&resolved, &self.downloads);
        let total_bytes = bundle_bytes(&resolved);
        let diffusion_bytes = resolved["components"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|component| {
                component["flag"]
                    .as_str()
                    .is_none_or(|flag| flag.is_empty() || flag == "diffusion-model")
            })
            .fold(0_u64, |total, component| {
                total.saturating_add(component["approx_bytes"].as_u64().unwrap_or_default())
            });
        let fit = quant::generation_fit_staged(
            (total_bytes > 0).then_some(total_bytes),
            hardware,
            (diffusion_bytes > 0).then_some(diffusion_bytes),
        );
        let gated_blocked = gated_blocked(bundle, &self.manage.hf_token_source);
        let gated = bundle["gated"] == true;
        let licensed = requires_license(bundle);
        let accepted = consent_accepted(bundle);
        let modality = bundle["modality"].as_str().unwrap_or("image");
        let origin = bundle["origin"].as_str().unwrap_or("builtin");

        let mut badges = row().gap_1().flex_wrap().items_center();
        if installed {
            badges = badges.child(crate::ember::badge("Installed", crate::ember::Tone::Success, cx));
        }
        if gated && !installed {
            badges = badges.child(crate::ember::badge(
                if gated_blocked { "Token required" } else { "Gated" },
                if gated_blocked {
                    crate::ember::Tone::Warning
                } else {
                    crate::ember::Tone::Neutral
                },
                cx,
            ));
        }
        if licensed && !installed {
            badges = badges.child(crate::ember::badge(
                if accepted {
                    "License accepted"
                } else {
                    "License required"
                },
                if accepted {
                    crate::ember::Tone::Success
                } else {
                    crate::ember::Tone::Warning
                },
                cx,
            ));
        }
        if modality == "video" {
            badges = badges.child(crate::ember::badge(
                if bundle["supports_init_image"] == true {
                    "Image → video"
                } else {
                    "Text → video"
                },
                crate::ember::Tone::Neutral,
                cx,
            ));
        }
        badges = badges.child(crate::ember::badge(
            quant::fit_label(fit),
            match fit {
                quant::QuantFit::Gpu | quant::QuantFit::System => crate::ember::Tone::Success,
                quant::QuantFit::Offload => crate::ember::Tone::Warning,
                quant::QuantFit::None => crate::ember::Tone::Danger,
                quant::QuantFit::Unknown => crate::ember::Tone::Neutral,
            },
            cx,
        ));

        let mut meta = vec![if modality == "video" { "Video" } else { "Image" }.to_owned()];
        if origin == "custom" {
            meta.push("Yours".to_owned());
        }
        if let Some(license) = bundle["license"].as_str().filter(|value| !value.is_empty()) {
            meta.push(license.to_owned());
        }
        if total_bytes > 0 {
            meta.push(format!("~{}", downloads::format_bytes(total_bytes)));
        }

        let mut card_div = card(cx, radius::CARD)
            .p(px(14.))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .items_center()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(label.clone()),
                    )
                    .child(badges),
            )
            .child(caption(meta.join(" · "), cx))
            .child(hint(
                bundle["summary"].as_str().unwrap_or_default().to_owned(),
                cx,
            ));
        if gated && gated_blocked && !installed {
            card_div = card_div.child(caption(
                "Gated on Hugging Face. Accept its terms there and save an access token above before installing.",
                cx,
            ));
        }

        let components = bundle["components"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let mut component_list = column().gap_2();
        for (component_index, component) in components.iter().enumerate() {
            let component_key = component["repo_id"].as_str().unwrap_or_default();
            let role = component["role"].as_str().unwrap_or("File").to_owned();
            let flag = component["flag"]
                .as_str()
                .filter(|value| !value.is_empty())
                .map(|flag| format!("--{flag}"))
                .unwrap_or_else(|| "-m".to_owned());
            let mut item = column()
                .gap(px(space::XS))
                .child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .items_center()
                        .child(div().font_weight(FontWeight::MEDIUM).child(role))
                        .child(caption(format!("{component_key} · {flag}"), cx)),
                );
            let options = component["variants"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if !options.is_empty() {
                let selected =
                    selected_label(component, chosen.get(&component_index).map(String::as_str));
                let mut option_row = row().gap_1().flex_wrap();
                for (variant_index, option) in options.iter().enumerate() {
                    let option_label = option["label"].as_str().unwrap_or_default().to_owned();
                    let mut display = option_label.clone();
                    if let Some(bytes) = option["approx_bytes"].as_u64() {
                        display.push_str(&format!(" · {}", downloads::format_bytes(bytes)));
                    }
                    let bundle_for_click = bundle.clone();
                    let label_for_click = option_label.clone();
                    option_row = option_row.child(
                        crate::ember::choice_button(
                            format!("sdcpp-variant-{id}-{component_index}-{variant_index}"),
                            display,
                            option_label == selected,
                            cx,
                        )
                        .disabled(
                            self.busy
                                || self.sdcpp.installing.is_some()
                                || self.sdcpp.saving,
                        )
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.sdcpp
                                .choose_variant(&bundle_for_click, component_index, label_for_click.clone());
                            cx.notify();
                        })),
                    );
                }
                item = item.child(option_row);
                if let Some(note) = options
                    .iter()
                    .find(|option| option["label"].as_str() == Some(selected.as_str()))
                    .and_then(|option| option["note"].as_str())
                    .filter(|note| !note.is_empty())
                {
                    item = item.child(caption(note.to_owned(), cx));
                }
            } else if let Some(bytes) = component["approx_bytes"].as_u64() {
                item = item.child(caption(downloads::format_bytes(bytes), cx));
            }
            component_list = component_list.child(item);
        }
        card_div = card_div.child(component_list);

        let installing_this = self
            .sdcpp
            .installing
            .as_deref()
            .is_some_and(|id| id == bundle_id(bundle));
        let install_label = if queued {
            "Queued".to_owned()
        } else if installed {
            "Installed".to_owned()
        } else if installing_this {
            "Queuing…".to_owned()
        } else {
            format!("Install all {} files", components.len())
        };
        let install_blocked = gated && gated_blocked;
        let mut actions = row().gap_2().flex_wrap().child(
            control(
                format!("sdcpp-install-{id}"),
                install_label,
                !installed && !queued,
                cx,
            )
            .disabled(
                queued
                    || installed
                    || install_blocked
                    || self.busy
                    || self.sdcpp.installing.is_some()
                    || self.sdcpp.saving,
            )
            .on_click(cx.listener({
                let bundle = bundle.clone();
                let choices = chosen.clone();
                move |v, _, _, cx| v.sdcpp_install(bundle.clone(), choices.clone(), cx)
            })),
        );
        if origin == "custom" {
            let delete_id = bundle_id(bundle);
            if self.sdcpp.confirm_delete.as_deref() == Some(delete_id.as_str()) {
                actions = actions
                    .child(
                        control(
                            format!("sdcpp-confirm-delete-{id}"),
                            "Confirm forget",
                            true,
                            cx,
                        )
                        .danger()
                        .disabled(self.busy)
                        .on_click(cx.listener({
                            let id = delete_id.clone();
                            move |v, _, _, cx| v.sdcpp_delete_bundle(id.clone(), cx)
                        })),
                    )
                    .child(
                        control(
                            format!("sdcpp-cancel-delete-{id}"),
                            "Cancel",
                            false,
                            cx,
                        )
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.sdcpp.confirm_delete = None;
                            cx.notify();
                        })),
                    );
            } else {
                actions = actions.child(
                    control(format!("sdcpp-forget-{id}"), "Forget", false, cx)
                        .disabled(self.busy)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.sdcpp.confirm_delete = Some(delete_id.clone());
                            cx.notify();
                        })),
                );
            }
        }
        card_div.child(actions)
    }
}

fn ember_field_label(label: &'static str, cx: &App) -> Div {
    crate::ember::field_label(label, cx)
}

#[cfg(test)]
mod tests {
    use super::{
        assemble_body, bundle_bytes, bundle_id, bundle_installed, bundle_queued, consent_body,
        gated_blocked, hidden_bundle_count, license_required, queue_target, resolve_bundle,
        selected_label, visible_bundles,
    };
    use std::collections::{BTreeMap, HashSet};
    use serde_json::{Value, json};

    fn sample_bundle() -> Value {
        json!({
            "id": "flux1-schnell",
            "label": "FLUX.1 schnell",
            "modality": "image",
            "key": "black-forest-labs/flux1-schnell",
            "summary": "Fast image model",
            "model_id": "sdcpp-image:black-forest-labs/flux1-schnell",
            "installed": false,
            "gated": true,
            "featured": true,
            "origin": "builtin",
            "requires_license_acceptance": false,
            "consent": null,
            "components": [
                {
                    "repo_id": "city96/FLUX.1-schnell-gguf",
                    "path": "flux1-schnell-Q4_K_S.gguf",
                    "flag": "diffusion-model",
                    "role": "Diffusion model",
                    "gated": false,
                    "approx_bytes": 100,
                    "variants": [
                        {"label": "Q4_K_S", "path": "flux1-schnell-Q4_K_S.gguf", "approx_bytes": 100},
                        {"label": "Q8_0", "path": "flux1-schnell-Q8_0.gguf", "approx_bytes": 200, "note": "Larger"}
                    ]
                },
                {
                    "repo_id": "Comfy-Org/flux1-schnell",
                    "path": "ae.safetensors",
                    "flag": "vae",
                    "role": "VAE",
                    "gated": true,
                    "approx_bytes": 10
                }
            ]
        })
    }

    #[test]
    fn resolve_bundle_without_choices_preserves_bundle() {
        let bundle = sample_bundle();
        let resolved = resolve_bundle(&bundle, &BTreeMap::new());
        assert_eq!(resolved, bundle);
    }

    #[test]
    fn resolve_bundle_gives_a_chosen_quant_its_own_id_and_key() {
        let bundle = sample_bundle();
        let choices = BTreeMap::from([(0, "Q8_0".to_owned())]);
        let resolved = resolve_bundle(&bundle, &choices);
        assert_eq!(resolved["id"], "flux1-schnell-q8-0");
        assert_eq!(resolved["key"], "black-forest-labs/flux1-schnell-q8-0");
        let component = &resolved["components"][0];
        assert_eq!(component["path"], "flux1-schnell-Q8_0.gguf");
        assert_eq!(component["approx_bytes"], 200);
        assert_eq!(component["repo_id"], "city96/FLUX.1-schnell-gguf");
        assert_eq!(component["flag"], "diffusion-model");
        assert_eq!(resolved["components"][1], bundle["components"][1]);
    }

    #[test]
    fn unknown_variant_choice_leaves_bundle_unchanged() {
        let bundle = sample_bundle();
        let choices = BTreeMap::from([(1, "Full VAE".to_owned())]);
        let resolved = resolve_bundle(&bundle, &choices);
        assert_eq!(resolved["id"], "flux1-schnell");
        assert_eq!(resolved["components"], bundle["components"]);
    }

    #[test]
    fn resolve_bundle_builds_slug_in_component_order_and_keeps_model_id() {
        let bundle = json!({
            "id": "multi",
            "label": "Multi",
            "modality": "image",
            "key": "acme/multi",
            "model_id": "sdcpp-image:acme/multi",
            "components": [
                {
                    "repo_id": "acme/diffusion",
                    "path": "default.gguf",
                    "role": "Diffusion",
                    "variants": [{"label": "Q4_K_M", "path": "q4.gguf"}]
                },
                {
                    "repo_id": "acme/encoder",
                    "path": "default.safetensors",
                    "role": "Encoder",
                    "variants": [{"label": "F16", "path": "f16.safetensors"}]
                }
            ]
        });
        // Map order differs from component order; Electron pushes picked labels
        // while walking components, so the slug follows component order.
        let choices = BTreeMap::from([(1, "F16".to_owned()), (0, "Q4_K_M".to_owned())]);
        let resolved = resolve_bundle(&bundle, &choices);
        assert_eq!(resolved["id"], "multi-q4-k-m-f16");
        assert_eq!(resolved["key"], "acme/multi-q4-k-m-f16");
        assert_eq!(resolved["model_id"], "sdcpp-image:acme/multi");
        assert_eq!(resolved["components"][0]["path"], "q4.gguf");
        assert_eq!(resolved["components"][1]["path"], "f16.safetensors");
    }

    #[test]
    fn in_place_variant_keeps_id_and_key_and_rewrites_the_component() {
        let bundle = json!({
            "id": "minimax-h3",
            "label": "MiniMax H3",
            "modality": "video",
            "key": "minimax-ai/minimax-h3",
            "model_id": "sdcpp-video:minimax-ai/minimax-h3",
            "components": [
                {
                    "repo_id": "leejet/MiniMax-H3-GGUF",
                    "path": "minimax_h3_fl2va_pruned-Q4_K_M.gguf",
                    "flag": "diffusion-model",
                    "role": "Diffusion model",
                    "variants": [
                        {"label": "FL2VA · pruned Q4_K_M", "path": "minimax_h3_fl2va_pruned-Q4_K_M.gguf", "in_place": true, "approx_bytes": 100},
                        {"label": "Ref2VA · pruned Q2_K_M", "path": "minimax_h3_ref2va_pruned-Q2_K_M.gguf", "in_place": true, "approx_bytes": 50}
                    ]
                },
                {
                    "repo_id": "Comfy-Org/MiniMax-H3",
                    "path": "vae.safetensors",
                    "flag": "vae",
                    "role": "VAE"
                }
            ]
        });
        let choices = BTreeMap::from([(0, "Ref2VA · pruned Q2_K_M".to_owned())]);
        let resolved = resolve_bundle(&bundle, &choices);
        assert_eq!(resolved["id"], "minimax-h3");
        assert_eq!(resolved["key"], "minimax-ai/minimax-h3");
        assert_eq!(
            resolved["components"][0]["path"],
            "minimax_h3_ref2va_pruned-Q2_K_M.gguf"
        );
        assert_eq!(resolved["components"][0]["approx_bytes"], 50);
        assert!(queue_target(&bundle, &choices).unwrap().get("bundle").is_some());
    }

    #[test]
    fn variant_flag_override_and_non_in_place_slug_work_together() {
        let bundle = json!({
            "id": "wan2.1-t2v-1.3b",
            "label": "Wan",
            "modality": "video",
            "key": "wan-ai/wan2.1-t2v-1.3b",
            "model_id": "sdcpp-video:wan-ai/wan2.1-t2v-1.3b",
            "components": [
                {
                    "repo_id": "city96/umt5-xxl-encoder-gguf",
                    "path": "Q8.gguf",
                    "flag": "t5xxl",
                    "role": "Text encoder",
                    "variants": [
                        {"label": "fp16", "repo_id": "Comfy-Org/Wan", "path": "fp16.safetensors", "approx_bytes": 9},
                        {"label": "Q4_K_M", "path": "q4.gguf", "flag": "llm", "approx_bytes": 4}
                    ]
                },
                {
                    "repo_id": "madebyollin/taehv",
                    "path": "tae.safetensors",
                    "flag": "tae",
                    "role": "Video decoder",
                    "variants": [
                        {"label": "Full VAE · higher quality", "repo_id": "Comfy-Org/Wan", "path": "vae.safetensors", "flag": "vae", "in_place": true, "approx_bytes": 7}
                    ]
                }
            ]
        });
        let choices = BTreeMap::from([
            (1, "Full VAE · higher quality".to_owned()),
            (0, "fp16".to_owned()),
        ]);
        let resolved = resolve_bundle(&bundle, &choices);
        assert_eq!(resolved["id"], "wan2.1-t2v-1.3b-fp16");
        assert_eq!(resolved["key"], "wan-ai/wan2.1-t2v-1.3b-fp16");
        let encoder = &resolved["components"][0];
        assert_eq!(encoder["repo_id"], "Comfy-Org/Wan");
        assert_eq!(encoder["path"], "fp16.safetensors");
        assert_eq!(encoder["flag"], "t5xxl");
        assert_eq!(encoder["approx_bytes"], 9);
        let decoder = &resolved["components"][1];
        assert_eq!(decoder["repo_id"], "Comfy-Org/Wan");
        assert_eq!(decoder["path"], "vae.safetensors");
        assert_eq!(decoder["flag"], "vae");
        assert_eq!(decoder["approx_bytes"], 7);
    }

    #[test]
    fn queue_target_uses_id_only_when_no_choices_were_made() {
        let bundle = sample_bundle();
        assert_eq!(
            queue_target(&bundle, &BTreeMap::new()).unwrap(),
            json!({"id": "flux1-schnell"})
        );
        let choices = BTreeMap::from([(0, "Q8_0".to_owned())]);
        let target = queue_target(&bundle, &choices).unwrap();
        assert!(target.get("id").is_none());
        assert_eq!(target["bundle"]["id"], "flux1-schnell-q8-0");
        assert_eq!(target["bundle"]["components"][0]["path"], "flux1-schnell-Q8_0.gguf");
    }

    #[test]
    fn selected_label_prefers_choice_then_default_path() {
        let bundle = sample_bundle();
        let component = &bundle["components"][0];
        assert_eq!(selected_label(component, None), "Q4_K_S");
        assert_eq!(selected_label(component, Some("Q8_0")), "Q8_0");
        let no_variants = &bundle["components"][1];
        assert_eq!(selected_label(no_variants, None), "");
    }

    #[test]
    fn license_and_token_gates_follow_bundle_flags() {
        let mut bundle = sample_bundle();
        assert!(!license_required(&bundle));
        bundle["requires_license_acceptance"] = json!(true);
        bundle["consent"] = json!({"id": "minimax", "version": "1", "accepted": false});
        assert!(license_required(&bundle));
        bundle["consent"]["accepted"] = json!(true);
        assert!(!license_required(&bundle));
        assert_eq!(consent_body(&bundle).unwrap(), json!({"bundle_id": "flux1-schnell"}));

        assert!(gated_blocked(&sample_bundle(), "none"));
        assert!(!gated_blocked(&sample_bundle(), "stored"));
        assert!(!gated_blocked(&sample_bundle(), "environment"));
        bundle["gated"] = json!(false);
        assert!(!gated_blocked(&bundle, "none"));
    }

    #[test]
    fn assemble_body_trims_and_validates_modality() {
        assert_eq!(
            assemble_body(" city96/FLUX.1-dev-gguf ", " flux.gguf ", None).unwrap(),
            json!({"repo_id": "city96/FLUX.1-dev-gguf", "path": "flux.gguf"})
        );
        assert_eq!(
            assemble_body("org/repo", "model.safetensors", Some("video")).unwrap(),
            json!({"repo_id": "org/repo", "path": "model.safetensors", "modality": "video"})
        );
        assert!(assemble_body("", "x", None).is_err());
        assert!(assemble_body("org/repo", "", None).is_err());
        assert!(assemble_body("org/repo", "x", Some("audio")).is_err());
    }

    #[test]
    fn shortlist_includes_featured_custom_and_installed() {
        let bundles = vec![
            json!({"id": "featured", "featured": true, "origin": "builtin", "installed": false}),
            json!({"id": "custom", "featured": false, "origin": "custom", "installed": false}),
            json!({"id": "installed", "featured": false, "origin": "builtin", "installed": true}),
            json!({"id": "other", "featured": false, "origin": "builtin", "installed": false}),
        ];
        let ids = |list: Vec<Value>| {
            list.into_iter()
                .map(|bundle| bundle_id(&bundle))
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(visible_bundles(&bundles, false)), vec!["featured", "custom", "installed"]);
        assert_eq!(ids(visible_bundles(&bundles, true)).len(), 4);
        assert_eq!(hidden_bundle_count(&bundles), 1);
        let no_featured = vec![json!({"id": "other", "featured": false, "origin": "builtin", "installed": false})];
        assert_eq!(ids(visible_bundles(&no_featured, false)), vec!["other"]);
        assert_eq!(hidden_bundle_count(&no_featured), 0);
    }

    #[test]
    fn installed_and_queued_checks_use_choices_and_download_jobs() {
        let bundle = sample_bundle();
        let installed_ids = HashSet::from(["sdcpp-image:black-forest-labs/flux1-schnell".to_owned()]);
        let resolved = resolve_bundle(&bundle, &BTreeMap::new());
        assert!(!bundle_installed(&bundle, &resolved, &BTreeMap::new(), &installed_ids));
        let mut installed_bundle = bundle.clone();
        installed_bundle["installed"] = json!(true);
        assert!(bundle_installed(&installed_bundle, &resolved, &BTreeMap::new(), &HashSet::new()));

        let choices = BTreeMap::from([(0, "Q8_0".to_owned())]);
        let resolved_quant = resolve_bundle(&bundle, &choices);
        // The resolved bundle keeps the catalog model_id, mirroring Electron.
        assert!(bundle_installed(&bundle, &resolved_quant, &choices, &installed_ids));

        let in_place_bundle = json!({
            "id": "minimax-h3",
            "components": [{
                "repo_id": "leejet/MiniMax-H3-GGUF",
                "path": "a.gguf",
                "variants": [{"label": "FL2VA", "path": "b.gguf", "in_place": true}]
            }]
        });
        let in_place_choices = BTreeMap::from([(0, "FL2VA".to_owned())]);
        let in_place_resolved = resolve_bundle(&in_place_bundle, &in_place_choices);
        assert!(!bundle_installed(
            &in_place_bundle,
            &in_place_resolved,
            &in_place_choices,
            &HashSet::new()
        ));

        let jobs = vec![
            json!({"kind": "sdcpp-bundle", "repo_id": "city96/FLUX.1-schnell-gguf", "status": "pending"}),
            json!({"kind": "gguf", "repo_id": "city96/FLUX.1-schnell-gguf", "status": "downloading"}),
        ];
        assert!(bundle_queued(&resolved, &jobs));
        assert!(!bundle_queued(&json!({"components": [{"repo_id": "other/repo"}]}), &jobs));
        assert!(!bundle_queued(
            &resolved,
            &[json!({"kind": "sdcpp-bundle", "repo_id": "city96/FLUX.1-schnell-gguf", "status": "completed"})]
        ));
    }

    #[test]
    fn bundle_bytes_sums_components_and_treats_unknown_sizes_as_zero() {
        let bundle = sample_bundle();
        assert_eq!(bundle_bytes(&bundle), 110);
        let mut missing = bundle;
        missing["components"][1].as_object_mut().unwrap().remove("approx_bytes");
        assert_eq!(bundle_bytes(&missing), 100);
    }
}
