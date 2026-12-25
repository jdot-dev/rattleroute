//! Metadata-only route editing. The live listener can preview a change, never
//! persist or activate it. The offline staging command creates a new file.
use super::{
    config::{Manifest, Route, Strategy},
    state::state_id,
};
use crate::ledger::{check_file, private_dir, read_private};
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeSet, fs::File, io::Write, path::Path};

pub(super) const PATCH_LIMIT: usize = 64 * 1024;
const MANIFEST_LIMIT: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EditError {
    Invalid,
    Stale,
    Unknown,
    RevisionUnavailable,
}
impl EditError {
    pub(super) fn code(self) -> &'static str {
        match self {
            Self::Invalid => "invalid_route_patch",
            Self::Stale => "stale_revision",
            Self::Unknown => "unknown_route",
            Self::RevisionUnavailable => "config_revision_unavailable",
        }
    }
}
impl IntoResponse for EditError {
    fn into_response(self) -> Response {
        let status = match self {
            Self::Invalid => StatusCode::BAD_REQUEST,
            Self::Stale => StatusCode::CONFLICT,
            Self::Unknown => StatusCode::NOT_FOUND,
            Self::RevisionUnavailable => StatusCode::SERVICE_UNAVAILABLE,
        };
        let code = self.code();
        (
            status,
            [("x-rr-stage", "refused"), ("x-rr-error", code)],
            Json(json!({"error":{"message":code,"code":code,"stage":"refused"}})),
        )
            .into_response()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Patch {
    revision: String,
    route: EditRoute,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditRoute {
    id: String,
    strategy: Strategy,
    targets: Vec<EditTarget>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditTarget {
    account: String,
    model: String,
    priority: u16,
}

fn valid_revision(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn require_revision(manifest: &Manifest) -> Result<(), EditError> {
    if valid_revision(&manifest.revision) {
        Ok(())
    } else {
        Err(EditError::RevisionUnavailable)
    }
}

pub(super) fn parse_patch(bytes: &[u8]) -> Result<Patch, EditError> {
    if bytes.is_empty() || bytes.len() > PATCH_LIMIT {
        return Err(EditError::Invalid);
    }
    let patch: Patch = serde_json::from_slice(bytes).map_err(|_| EditError::Invalid)?;
    if !valid_revision(&patch.revision)
        || !super::config::valid_id(&patch.route.id)
        || !(1..=128).contains(&patch.route.targets.len())
        || patch
            .route
            .targets
            .iter()
            .any(|t| !super::config::valid_id(&t.account) || !super::config::valid_model(&t.model))
    {
        return Err(EditError::Invalid);
    }
    Ok(patch)
}

// Intentionally no Serialize implementation for Manifest or Account. The
// allowlisted public projection omits endpoints, secret references, paths,
// grants, provider credentials, and any other operator-only settings.
fn route_projection(route: &Route) -> Value {
    json!({
        "id": route.id,
        "access": route.access,
        "strategy": route.strategy,
        "max_attempts": route.max_attempts.unwrap_or(1),
        "targets": route.targets.iter().map(|target| json!({
            "account": target.account, "model": target.model, "priority": target.priority
        })).collect::<Vec<_>>()
    })
}

pub(super) fn projection(manifest: &Manifest) -> Result<Value, EditError> {
    require_revision(manifest)?;
    Ok(json!({
        "revision": manifest.revision,
        "state_id": state_id(&manifest.state),
        "strategies": Strategy::ALL,
        "routes": manifest.routes.iter().map(route_projection).collect::<Vec<_>>()
    }))
}

pub(super) struct Draft {
    pub route: Route,
    pub before: Value,
    pub after: Value,
    revision: String,
}

impl Draft {
    pub(super) fn response(&self, selection: Value) -> Value {
        json!({
            "revision": self.revision,
            "valid":true, "applied":false, "changed":self.before != self.after,
            "before":self.before, "after":self.after, "selection":selection
        })
    }
}

pub(super) fn draft(manifest: &Manifest, patch: Patch) -> Result<Draft, EditError> {
    require_revision(manifest)?;
    if patch.revision != manifest.revision {
        return Err(EditError::Stale);
    }
    let old = manifest
        .routes
        .iter()
        .find(|route| route.id == patch.route.id)
        .ok_or(EditError::Unknown)?;
    if old.targets.len() != patch.route.targets.len() {
        return Err(EditError::Invalid);
    }

    // Only existing exact account/model identities may be moved. All their
    // capabilities, expected IDs and access/budget attributes stay unchanged.
    let mut seen = BTreeSet::new();
    let mut next = (*old).clone();
    next.strategy = patch.route.strategy;
    next.targets.clear();
    for requested in patch.route.targets {
        if !seen.insert((requested.account.clone(), requested.model.clone())) {
            return Err(EditError::Invalid);
        }
        let target = old
            .targets
            .iter()
            .find(|target| target.account == requested.account && target.model == requested.model)
            .ok_or(EditError::Invalid)?;
        let mut target = (*target).clone();
        target.priority = requested.priority;
        next.targets.push(target);
    }
    manifest
        .validate_route(&next)
        .map_err(|_| EditError::Invalid)?;
    Ok(Draft {
        before: route_projection(old),
        after: route_projection(&next),
        route: next,
        revision: manifest.revision.clone(),
    })
}

// Modify the already validated raw document so that untouched operator fields
// (including provider preset references) are preserved exactly as values,
// without materializing keys or reconstructing Account with runtime secrets.
fn staged_bytes(source: &[u8], draft: &Draft) -> Result<Vec<u8>, &'static str> {
    let mut doc: Value = serde_json::from_slice(source).map_err(|_| "invalid route manifest")?;
    let route = doc["routes"]
        .as_array_mut()
        .ok_or("invalid route array")?
        .iter_mut()
        .find(|r| r["id"] == draft.route.id)
        .ok_or("route no longer found")?;
    route["strategy"] = json!(draft.route.strategy);
    let targets = route["targets"]
        .as_array_mut()
        .ok_or("invalid route targets")?;
    let mut new_targets = Vec::with_capacity(targets.len());
    for target in &draft.route.targets {
        let old = targets
            .iter()
            .find(|v| v["account"] == target.account && v["model"] == target.model)
            .ok_or("target no longer found")?;
        let mut value = old.clone();
        value["priority"] = json!(target.priority);
        new_targets.push(value);
    }
    *targets = new_targets;
    let mut bytes = serde_json::to_vec_pretty(&doc).map_err(|_| "cannot encode route manifest")?;
    bytes.push(b'\n');
    Ok(bytes)
}

pub(super) fn stage(
    source: &Path,
    patch_file: &Path,
    output: &Path,
) -> Result<Value, &'static str> {
    let source_bytes =
        read_private(source, MANIFEST_LIMIT).map_err(|_| "expected private route manifest")?;
    let manifest = Manifest::from_bytes(&source_bytes)?;
    let patch_bytes = read_private(patch_file, PATCH_LIMIT as u64)
        .map_err(|_| "expected private patch JSON file")?;
    let patch = parse_patch(&patch_bytes).map_err(EditError::code)?;
    let draft = draft(&manifest, patch).map_err(EditError::code)?;
    if output == source
        || output == patch_file
        || output == manifest.state
        || manifest
            .accounts
            .iter()
            .any(|a| a.lease.as_deref() == Some(output))
    {
        return Err("staged output must not be a source, patch, state or lease path");
    }
    let bytes = staged_bytes(&source_bytes, &draft)?;
    let staged = Manifest::from_bytes(&bytes)?;
    let dir = private_dir(output)
        .map_err(|_| "expected new absolute output in private 0700 directory")?;
    #[cfg(unix)]
    let mut file = {
        use std::os::unix::fs::PermissionsExt;
        tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o600))
            .tempfile_in(dir)
            .map_err(|_| "cannot create private staging file")?
    };
    #[cfg(not(unix))]
    return Err("private staging unsupported on this platform");

    // Complete and synchronize a private temporary file before publishing it.
    // Recheck the source CAS at the last point before the no-clobber publish.
    // There is no live activation. The staged candidate records which revision
    // it came from; the operator must recheck before any later activation.
    #[cfg(unix)]
    {
        file.write_all(&bytes)
            .and_then(|_| file.as_file().sync_all())
            .map_err(|_| "cannot persist private staging file")?;
        let current = read_private(source, MANIFEST_LIMIT)
            .map_err(|_| "source unavailable; re-read and retry")?;
        if current != source_bytes {
            return Err("stale_revision");
        }
        let staged_file = file
            .persist_noclobber(output)
            .map_err(|_| "cannot create new output; existing files are never overwritten")?;
        check_file(output, Some(&staged_file)).map_err(|_| "check staged output permissions")?;
        File::open(dir)
            .and_then(|d| d.sync_all())
            .map_err(|_| "staged file created; check directory durability")?;
        Ok(json!({
            "source_revision": manifest.revision,
            "staged_revision": staged.revision,
            "staged":true,
            "applied":false,
            "changed":draft.before != draft.after,
            "before":draft.before,
            "after":draft.after
        }))
    }
}

#[cfg(all(test, unix))]
mod tests;
