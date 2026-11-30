//! [`ValidProject`]: a project known to be valid.
//!
//! `Project`'s fields are public so that files, migrations and tests can build and inspect one
//! freely, so a `Project` can hold anything. The edit operations and the [`Editor`] take and give
//! a `ValidProject` instead: it reads as a `Project` (through `Deref`) but cannot be changed in
//! place, and only two things make one, [`ValidProject::check`] (the full validation) and
//! [`crate::edit::commit`] (an edit's checks, which validate what the edit changed against a state
//! already known to be valid). To change one, take a copy ([`ValidProject::to_project`]), change
//! it and pass it back through either.
//!
//! [`Editor`]: crate::edit::session::Editor

use std::ops::Deref;
use std::sync::Arc;

use serde::{Serialize, Serializer};

use crate::error::Result;
use crate::schema::Project;

/// A project that passed validation; see the [module documentation](self).
///
/// It cannot be changed in place:
///
/// ```compile_fail
/// fn widen(p: &mut splice_model::ValidProject) {
///     p.width = 0;
/// }
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct ValidProject(Arc<Project>);

impl ValidProject {
    /// Validate a project in full (the reference's `validateProject` and the native checks:
    /// tracks that exist, pictures on the frame grid, no overlaps).
    pub fn check(project: Project) -> Result<ValidProject> {
        crate::migrate::validate_native(&project)?;
        Ok(ValidProject(Arc::new(project)))
    }
    /// A project an edit's checks accepted.
    pub(crate) fn checked_edit(project: Project) -> ValidProject {
        ValidProject(Arc::new(project))
    }
    /// The project.
    pub fn project(&self) -> &Project {
        &self.0
    }
    /// The shared project.
    pub fn as_arc(&self) -> &Arc<Project> {
        &self.0
    }
    /// A copy to change (it shares every clip and media item until they are changed).
    pub fn to_project(&self) -> Project {
        (*self.0).clone()
    }
    /// The project, to change.
    pub fn into_project(self) -> Project {
        Arc::unwrap_or_clone(self.0)
    }
    /// Whether two are the same state (not a copy).
    pub fn ptr_eq(a: &ValidProject, b: &ValidProject) -> bool {
        Arc::ptr_eq(&a.0, &b.0)
    }
}

impl Deref for ValidProject {
    type Target = Project;
    fn deref(&self) -> &Project {
        &self.0
    }
}

impl AsRef<Project> for ValidProject {
    fn as_ref(&self) -> &Project {
        &self.0
    }
}

impl Serialize for ValidProject {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl TryFrom<Project> for ValidProject {
    type Error = crate::error::ModelError;
    fn try_from(project: Project) -> Result<ValidProject> {
        ValidProject::check(project)
    }
}
