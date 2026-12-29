//! What a question says that the arguments do not: the files a call writes, by the names they get
//! and with every one that comes along, and which of the user's own it changes.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::tools::{Tool, one_line};
use crate::app::SpliceApp;

/// The question for a call with its files in full; none where the arguments say it all, or where
/// the call will be refused.
pub(super) fn in_full(app: &mut SpliceApp, tool: &Tool, a: &Value) -> Option<String> {
    let says = |app: &SpliceApp, a: &Value| one_line(&(tool.says)(app.doc.project(), a));
    let at = |p: &Path| one_line(&p.display().to_string());
    let name = |p: &Path| one_line(&p.file_name().unwrap_or_default().to_string_lossy());
    let path = || Some(PathBuf::from(a["path"].as_str()?.trim()));
    match tool.name {
        "export_video" => {
            let s = super::deliver::settings(app, a).ok()?;
            let mut with = a.clone();
            with["path"] = json!(s.makes().display().to_string());
            let selection: Vec<_> = app.selection.iter().cloned().collect();
            let drawn = crate::export::drawn(app.doc.project(), &selection, &s).filter(|_| s.lost);
            let lost = super::deliver::lost_too(app, drawn).unwrap_or_default();
            // (Said below, one by one.)
            with["lost_agreed"] = json!(false);
            let said = says(app, &with);
            let beside = app.caption_plan(&s).ok()?.0;
            let beside: Vec<String> = beside.iter().map(|t| name(&t.path)).collect();
            let said = if beside.is_empty() {
                said
            } else {
                format!("{said}, and the captions beside it: {}", beside.join(", "))
            };
            Some(said + &lost)
        }
        "export_timeline" => {
            let of = a["name"].as_str().map(str::to_string);
            let of = of.or_else(|| Some(app.doc.root_project().ok()?.name.clone()))?;
            let of = one_line(&splice_interchange::api::safe(of.trim()));
            let has = |f: &str| a["formats"].as_array().is_some_and(|l| l.iter().any(|x| x == f));
            let mut files = Vec::new();
            for (format, end) in [("fcpxml", "fcpxml"), ("fcp7_xml", "xml"), ("otio", "otio")] {
                files.extend(has(format).then(|| format!("{of}.{end}")));
            }
            files.extend(has("edl").then(|| format!("{of}-V1.edl and so on, one for each picture track")));
            files.extend(
                (has("edl") && a["sound_edl"] == true).then(|| format!("{of}-A1.edl and so on, for the sound")),
            );
            files.push(format!("{of}-REPORT.txt"));
            Some(format!("{}: {}", says(app, a), files.join(", ")))
        }
        "export_aaf" if a["copy_sound"] == true => {
            let folder = path()?.with_file_name(crate::turnovers::sound_folder(&path()?));
            Some(format!("{}, and its sound as WAVs into the new folder {}", says(app, a), at(&folder)))
        }
        "save_project" => {
            let to = app.doc.save_target(path().as_deref()).ok()?;
            Some(match a["path"].is_string() {
                true => says(app, &json!({ "path": to.display().to_string() })),
                false => format!("{} in its file {}", says(app, a), at(&to)),
            })
        }
        "save_to_premiere" => {
            let f = app.doc.foreign.as_ref()?;
            let kept = f.disk.as_ref().filter(|d| d.ours).and_then(|d| d.backup.clone()).or_else(|| {
                let mut all = (1..=crate::interchange::BACKUP_COPIES)
                    .map(|n| crate::interchange::premiere_backup_numbered(&f.path, n));
                all.find(|p| !p.exists())
            })?;
            Some(format!(
                "Save this edit into the Premiere project it was opened from, {}. That file is changed; as it was it \
                 is kept beside it as {}",
                at(&f.path),
                name(&kept)
            ))
        }
        "get_speech_model" if !a["file"].is_string() => {
            let m = splice_speech::models::named(a["model"].as_str()?)?;
            // (Where it is there, the arguments say it all.)
            let folder = app.speech.models_folder();
            let from = splice_speech::models::PLACE;
            (!m.is_in(folder)).then(|| {
                let (mb, to) = (m.megabytes(), at(folder));
                format!("Fetch the speech model “{}”, {mb} MB from {from}, into {to}, and use it from now on", m.name)
            })
        }
        "get_model" if a["remove"] != true => {
            let p = splice_models::packs::named(a["model"].as_str()?)?;
            let (folder, name) = (app.models.folder(), p.name);
            Some(match p.is_in(folder) {
                true => format!("Look whether the model “{name}” is there (it is)"),
                false => {
                    let (mb, from, to) = (p.megabytes(), p.place, at(&p.folder(folder)));
                    format!("Fetch the model “{name}”, {mb} MB from {from}, into {to}. Its licence: {}", p.licence)
                }
            })
        }
        "separate_sound" if a["into"] != "off" => {
            Some(format!("{}. {}", says(app, a), super::separate::work_of(app, a)?))
        }
        "open_project" if !a["path"].is_string() && a["autosave"].is_number() => {
            if app.recoveries.is_empty() {
                app.find_recoveries();
            }
            let r = app.recoveries.get(usize::try_from(a["autosave"].as_u64()?).ok()?)?;
            let ago = crate::document::ago(crate::document::unix_now(), r.info.saved_at);
            Some(format!("{}: “{}”, kept {ago}", says(app, a), one_line(&r.info.name)))
        }
        "proxies" if a["action"] == "make" && !a["folder"].is_string() => {
            Some(format!("{}, in {}", says(app, a), at(&SpliceApp::proxy_folder(&app.prefs, &app.config_dir))))
        }
        "render_queue" => super::deliver::queue_question(app, a),
        _ => None,
    }
}
