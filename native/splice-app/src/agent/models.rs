//! The tool that brings in the models other tools need ([`crate::models_ui`]).

use serde_json::json;
use splice_models::PACKS;
use splice_models::packs::named;

use super::schema::{choice, flag, object};
use super::tools::{ASKS, Did, ENDS, Kind, Offer, Tool};
use crate::commands::Command;
use crate::models_ui::Do;

pub(super) fn offered(what: &Do) -> Offer {
    match what {
        Do::Fetch(_) | Do::Remove(_) => Offer::Tool("get_model"),
        Do::Stop => ENDS,
        Do::Show | Do::Close => ASKS,
    }
}

pub fn tools() -> Vec<Tool> {
    let ids: Vec<&str> = PACKS.iter().map(|p| p.id).collect();
    vec![Tool {
        name: "get_model",
        kind: Kind::Files,
        about: "Fetches a model another tool says it needs, once, if the user agrees (another program cannot).",
        schema: object(
            &[("model", choice(&ids, "Which.")), ("remove", flag("Delete it from this computer instead."))],
            &["model"],
        ),
        run: |app, a| {
            let pack = named(a["model"].as_str().unwrap_or_default()).ok_or("There is no such model.")?;
            if a["remove"] == true {
                if app.outside() {
                    return Err(format!(
                        "Only the user can remove the model “{}”: in Splice's window, under Window, “Models…”.",
                        pack.name
                    ));
                }
                app.run(Command::Models(Do::Remove(pack.id)))?;
                return Ok(Did::Said("It is removed.".into()));
            }
            let Err(why) = app.needs_pack(pack.id) else { return Ok(Did::Said("It is there already.".into())) };
            if app.outside() {
                return Err(why);
            }
            // (It may have gone since the question was made, also by a call before this one.)
            let now = super::says::in_full(app, super::tools::named("get_model").ok_or("There is no such tool.")?, a);
            if now.is_none() || app.asked_of_this_call() != now.as_deref() {
                return Err(format!(
                    "The model “{}” is not there any more, and the user was not asked whether to fetch it. Call this again: they are asked then.",
                    pack.name
                ));
            }
            let (over, waits) = app.fetch_for_tool(pack)?;
            let then = move |_: &mut crate::app::SpliceApp| {
                drop(waits);
                Ok(json!({ "model": pack.id, "state": "is there" }).to_string())
            };
            Ok(Did::Once(over, Box::new(then)))
        },
        says: |_, a| match named(a["model"].as_str().unwrap_or_default()) {
            Some(p) if a["remove"] == true => format!("Remove the model “{}” from this computer", p.name),
            Some(p) => format!(
                "Fetch the model “{}”, if it is not there yet: {} MB from {}, into Splice's settings folder",
                p.name,
                p.megabytes(),
                p.place
            ),
            None => "Fetch a model".into(),
        },
    }]
}
