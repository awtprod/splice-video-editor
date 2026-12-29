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
                app.run(Command::Models(Do::Remove(pack.id)))?;
                return Ok(Did::Said("It is removed.".into()));
            }
            let Err(why) = app.needs_pack(pack.id) else { return Ok(Did::Said("It is there already.".into())) };
            if app.outside() {
                return Err(why);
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
                "Fetch the model “{}”, {} MB from {}, into Splice's settings folder",
                p.name,
                p.megabytes(),
                p.place
            ),
            None => "Fetch a model".into(),
        },
    }]
}
