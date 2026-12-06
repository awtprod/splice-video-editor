//! Interchange for `splice-model` projects.
//!
//! The formats are ported from the reference application, which works on its own project shape
//! (float seconds). A `splice-model` project goes out through that shape
//! (`splice_model::migrate::export_reference`): its exact times become the floats the reference
//! would hold, and the cut list snaps them to frames exactly as the reference does, so a native
//! project and the reference project it came from export the same files. An imported timeline
//! comes in the other way (`import_reference`): the reader's project, its rate read as the exact
//! rational, picture positions on the frame grid, with anything the migration snapped or refused
//! reported next to the reader's own warnings.

use serde_json::Value;
use splice_model::Project;
use splice_model::migrate::{self, ImportOptions, MigrationReport};

use crate::api::{self, Env, Exported};
use crate::cut::{InterchangeError, Result};

/// Exports a `splice-model` project (see [`api::export_timeline`]).
pub fn export_project(project: &Project, options: &Value, env: &Env<'_>) -> Result<Exported> {
    let reference = migrate::export_reference(project);
    api::export_timeline(&reference, options, env)
}

/// An imported timeline as a `splice-model` project.
#[derive(Debug, Clone)]
pub struct ImportedProject {
    /// The project.
    pub project: Project,
    /// What the timeline file could not give (the reader's compatibility warnings, also in
    /// `project.compatibility_warnings`), then anything the migration to exact time changed.
    pub warnings: Vec<String>,
    /// The migration's own report.
    pub migration: MigrationReport,
    /// The project in the reference's shape, as the reader built it.
    pub reference: Value,
}

/// Imports a timeline file's bytes into a `splice-model` project (see [`api::import_bytes`]).
pub fn import_project(filename: &str, data: &[u8], options: &Value, env: &Env<'_>) -> Result<ImportedProject> {
    let reference = api::import_bytes(filename, data, options, env)?;
    let imported = migrate::import_reference(&reference, ImportOptions::default())
        .map_err(|e| InterchangeError(format!("The imported timeline is not a valid Splice project: {e}")))?;
    let mut warnings: Vec<String> = reference
        .get("compatibilityWarnings")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(|w| w.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    let report = imported.report;
    for off in &report.off_grid {
        warnings.push(format!(
            "{}: {} s was off the {} grid by {} and was placed at {} s.",
            off.path,
            crate::py::repr(off.seconds),
            off.grid,
            crate::py::g(off.off),
            crate::py::repr(off.snapped.as_secs_f64())
        ));
    }
    warnings.extend(report.notes.iter().cloned());
    let mut project = imported.project;
    project.compatibility_warnings = Some(warnings.clone());
    Ok(ImportedProject { project, warnings, migration: report, reference })
}
