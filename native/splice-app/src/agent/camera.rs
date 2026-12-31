//! The tools for 3D camera tracking: how a clip's camera moved, and what stands in the scene it saw;
//! and for pinned corners ([`crate::pin_ui`]). Each runs the interface's own commands ([`crate::camera`]).

use serde_json::{Value, json};
use splice_engine::camera::{Movement, Options};
use splice_model::camera::{Camera, Stands};
use splice_model::schema::Clip;

use super::schema::{choice, flag, list, number, object, seconds, text};
use super::tools::{Did, Kind, Measure, Tool, at, clip_of, these, time_of};
use crate::app::SpliceApp;
use crate::camera::{CameraEdit, quality};
use crate::commands::Command;
use crate::effects::ClipFx;
use crate::pin_ui::PinEdit;

type Run = Result<Did, String>;

/// Points a listing has at most: enough to choose a floor by.
const LISTED: usize = 60;
const STANDS: [(&str, Stands); 4] =
    [("facing", Stands::Faces), ("upright", Stands::Upright), ("flat", Stands::Lies), ("surface", Stands::Surface)];

pub fn tools() -> Vec<Tool> {
    let spot = |about: &str| list(number(0.0, 100.0, ""), 2, 2, about);
    let three = |most: f64, about: &str| list(number(-most, most, ""), 3, 3, about);
    vec![
        Tool {
            name: "track_camera",
            kind: Kind::Change,
            about: "Finds out how the camera of a clip moved in 3D, so that place_in_scene can stand titles, pictures and clips in the scene. The camera has to go past things that stand still. The answer says how good it is. Something large that moves by itself, or a person close to the lens, can be taken for the scene: tell the user what the answer asks, and mask it out or give the focal length. To stand things on the floor choose it then: look, get scene_points, and give floor the places of 3 or more that lie on it.",
            schema: object(
                &[
                    ("clip", text("The footage.")),
                    (
                        "movement",
                        choice(
                            &["any", "moves", "turns"],
                            "If it is known; turns: a tripod. moves also answers the question whether it stood on one.",
                        ),
                    ),
                    ("focal", number(8.0, 2000.0, "The lens' focal length if known, mm for a 36 mm wide picture.")),
                    (
                        "leave_out_masked",
                        flag(
                            "Not what is inside the clip's masks (people, cars), also masks with enabled false: a mask only for this is best that, as others cut the picture.",
                        ),
                    ),
                    ("in_out", flag("Only between the In and Out points.")),
                    (
                        "floor",
                        list(
                            spot("[x, y]"),
                            3,
                            100,
                            "Only this: points on the floor, [x, y] in percent of the frame at \"at\".",
                        ),
                    ),
                    ("middle", spot("Only this, or with floor: the point that is 0, 0, 0 of the scene, [x, y].")),
                    ("at", seconds("The moment for floor and middle (the playhead if not given).")),
                    ("remove", flag("Take the camera away.")),
                ],
                &["clip"],
            ),
            run: track_camera,
            says: |p, a| {
                let who = these(p, &a["clip"]);
                if a["remove"] == true {
                    format!("Take the tracked camera off {who}")
                } else if a["floor"].is_array() {
                    format!("Choose the floor in the scene of {who} at {}", at(p, &a["at"]))
                } else if a["middle"].is_array() {
                    format!("Choose the middle of the scene of {who}")
                } else {
                    format!("Track the camera of {who}")
                }
            },
        },
        Tool {
            name: "scene_points",
            kind: Kind::Look,
            about: "The points that track_camera followed in a clip, where they are seen at a moment: x and y in percent of the frame, how far away, and their place in the scene.",
            schema: object(
                &[("clip", text("The footage.")), ("at", seconds("The moment (the playhead if not given)."))],
                &["clip"],
            ),
            run: scene_points,
            says: |p, a| format!("Look at the points in the scene of {}", these(p, &a["clip"])),
        },
        Tool {
            name: "place_in_scene",
            kind: Kind::Change,
            about: "Stands a title, a picture or a clip in the scene of a clip that track_camera was used on: it stays there while the camera moves. Give x and y, where in the frame it is to be at \"at\"; look at the result at several times. Its own position, scale and rotation go on working on its sheet.",
            schema: object(
                &[
                    ("clip", text("What is to stand there.")),
                    ("scene", text("The footage whose camera was tracked.")),
                    ("x", number(0.0, 100.0, "Percent of the frame from the left.")),
                    ("y", number(0.0, 100.0, "Percent from the top.")),
                    ("at", seconds("The moment (the playhead if not given).")),
                    (
                        "stands",
                        choice(
                            &STANDS.map(|s| s.0),
                            "facing the camera, upright or flat on the floor (choose the floor first), or on the surface that is there.",
                        ),
                    ),
                    ("position", three(1e6, "Or its place in the scene: across, down, away.")),
                    ("rotation", three(3600.0, "Degrees about those three.")),
                    ("width", number(1e-4, 1e6, "How wide its frame is there.")),
                    ("out", flag("Take it out: flat on the frame again.")),
                ],
                &["clip"],
            ),
            run: place_in_scene,
            says: |p, a| {
                let who = these(p, &a["clip"]);
                match (a["out"] == true, a["scene"].is_string()) {
                    (true, _) => format!("Take {who} out of its scene"),
                    (_, true) => format!("Stand {who} in the scene of {}", these(p, &a["scene"])),
                    _ => format!("Move {who} in its scene"),
                }
            },
        },
        Tool {
            name: "corner_pin",
            kind: Kind::Change,
            about: "Bends the picture of a clip or title so that its four corners lie on a screen, a sign, a poster or a wall that is seen at an angle. Give corners, or an earlier pin; with follow they then go along with that surface in the footage below, as keyframes. Look at the footage large before, and at the result at several times.",
            schema: object(
                &[
                    ("clip", text("What is to lie on the surface.")),
                    (
                        "corners",
                        list(
                            list(number(-200.0, 300.0, ""), 2, 2, "[x, y]"),
                            4,
                            4,
                            "Where its corners are to be, [x, y] in percent of the frame, in the order upper left, upper right, lower right, lower left as its own picture has them.",
                        ),
                    ),
                    ("at", seconds("The moment that corners and follow are for (the playhead if not given).")),
                    (
                        "keyframe",
                        flag("Keyframes for the corners, to move them by hand: give corners at several times."),
                    ),
                    ("follow", text("The footage clip whose surface they are on: they go along with it.")),
                    ("off", flag("Not pinned; the corners are kept. false: on again.")),
                    ("remove", flag("Take the pin and its keyframes away.")),
                ],
                &["clip"],
            ),
            run: corner_pin,
            says: |p, a| {
                let who = these(p, &a["clip"]);
                if a["remove"] == true {
                    format!("Take the corner pin off {who}")
                } else if a["follow"].is_string() {
                    format!("Pin the corners of {who} to a surface in {}", these(p, &a["follow"]))
                } else if a["off"].is_boolean() && !a["corners"].is_array() {
                    format!("Switch the corner pin of {who} {}", if a["off"] == true { "off" } else { "on" })
                } else {
                    format!("Pin the corners of {who} at {}", at(p, &a["at"]))
                }
            },
        },
    ]
}

fn corner_pin(app: &mut SpliceApp, a: &Value) -> Run {
    let p = app.doc.project().clone();
    let clip = clip_of(&p, &a["clip"])?;
    let c = p.clip(&clip).cloned().expect("looked up");
    if a["remove"] == true || a["off"].is_boolean() {
        let mut fx = ClipFx::of(&c);
        if a["remove"] == true {
            crate::pin_ui::clear(&mut fx);
        } else {
            fx.pin.get_or_insert_with(Default::default).enabled = (a["off"] == true).then_some(false);
        }
        app.run(Command::SetFx(clip.clone(), Box::new(fx)))?;
    }
    if (a["corners"].is_array() || a["follow"].is_string())
        && let Some(t) = time_of(&p, &a["at"])?
    {
        app.doc.editor.time = t;
    }
    if let Some(list) = a["corners"].as_array() {
        let q: Vec<[f64; 2]> = list.iter().filter_map(spot).collect();
        let corners = <[[f64; 2]; 4]>::try_from(q).map_err(|_| "Give four corners, each [x, y].")?;
        app.run(Command::Pin(PinEdit::Put { clip: clip.clone(), corners, key: a["keyframe"] == true }))?;
    }
    if a["follow"].is_string() {
        let under = clip_of(&p, &a["follow"])?;
        app.run(Command::Pin(PinEdit::Follow { clip, under }))?;
        return Ok(Did::Measuring(Measure::Pin));
    }
    Ok(Did::Said(String::new()))
}

fn spot(v: &Value) -> Option<[f64; 2]> {
    Some([v[0].as_f64()? / 100.0, v[1].as_f64()? / 100.0])
}

fn track_camera(app: &mut SpliceApp, a: &Value) -> Run {
    let p = app.doc.project().clone();
    let clip = clip_of(&p, &a["clip"])?;
    if a["remove"] == true {
        app.run(Command::Camera(CameraEdit::Delete(clip)))?;
        return Ok(Did::Said(String::new()));
    }
    if !a["floor"].is_array() && !a["middle"].is_array() {
        let movement = match a["movement"].as_str() {
            Some("moves") => Movement::Moves,
            Some("turns") => Movement::Turns,
            _ => Movement::Any,
        };
        let options = Options { movement, focal: a["focal"].as_f64(), outside_masks: a["leave_out_masked"] == true };
        // (What was asked about is answered: tracking again as one that moves would find the same.)
        let asked = p.clip(&clip).and_then(|c| c.camera.as_ref()).is_some_and(|k| k.tripod == Some(true));
        if asked && options == (Options { movement: Movement::Moves, ..Options::default() }) && a["in_out"] != true {
            app.run(Command::Camera(CameraEdit::Moved(clip)))?;
            return Ok(Did::Said(String::new()));
        }
        app.run(Command::Camera(CameraEdit::Track { clip, options, marked: a["in_out"] == true }))?;
        return Ok(Did::Measuring(Measure::Camera));
    }
    if let Some(t) = time_of(&p, &a["at"])? {
        app.doc.editor.time = t;
    }
    let points = app.scene_points(&clip)?;
    let near = |v: &Value| {
        let at = spot(v).ok_or("A place is [x, y] in percent of the frame.")?;
        let far = |q: &[f64; 2]| (q[0] - at[0]).hypot(q[1] - at[1]);
        let best = points.iter().min_by(|a, b| far(&a.at).total_cmp(&far(&b.at)));
        best.filter(|q| far(&q.at) < 0.1).map(|q| q.index).ok_or(format!("No point is near {v}: see scene_points."))
    };
    let mut picks = a["floor"].as_array().into_iter().flatten().map(near).collect::<Result<Vec<_>, String>>()?;
    picks.sort_unstable();
    picks.dedup();
    if a["floor"].is_array() && picks.len() < 3 {
        return Err("Those places are nearest to fewer than three points: spread them more (see scene_points).".into());
    }
    let origin = a.get("middle").filter(|m| m.is_array()).map(near).transpose()?;
    app.run(Command::Camera(CameraEdit::Floor { clip, picks, origin }))?;
    Ok(Did::Said(String::new()))
}

fn scene_points(app: &mut SpliceApp, a: &Value) -> Run {
    let p = app.doc.project().clone();
    let clip = clip_of(&p, &a["clip"])?;
    let now = app.doc.editor.time;
    if let Some(t) = time_of(&p, &a["at"])? {
        app.doc.editor.time = t;
    }
    let points = app.scene_points(&clip);
    app.doc.editor.time = now;
    let points = points?;
    let step = points.len().div_ceil(LISTED).max(1);
    let row = |q: &crate::camera::Spot| {
        let (x, y) = (round(q.at[0] * 100.0), round(q.at[1] * 100.0));
        json!({ "x": x, "y": y, "away": round(q.away), "scene": q.scene.map(round) })
    };
    let rows: Vec<Value> = points.iter().step_by(step).map(row).collect();
    Ok(Did::Said(json!({ "seenHere": points.len(), "points": rows }).to_string()))
}

fn place_in_scene(app: &mut SpliceApp, a: &Value) -> Run {
    let p = app.doc.project().clone();
    let clip = clip_of(&p, &a["clip"])?;
    if a["out"] == true {
        app.run(Command::Camera(CameraEdit::Take(clip)))?;
        return Ok(Did::Said(String::new()));
    }
    if let Some(t) = time_of(&p, &a["at"])? {
        app.doc.editor.time = t;
    }
    let was = p.clip(&clip).and_then(|c| c.placed.clone());
    let camera = match a["scene"].is_string() {
        true => {
            let of = clip_of(&p, &a["scene"])?;
            let camera = p.clip(&of).and_then(|c| c.camera.as_ref()).map(|c| c.id.clone());
            Some(camera.ok_or("The camera of that clip is not tracked: use track_camera first.")?)
        }
        false => was.as_ref().map(|s| s.camera.clone()),
    };
    let camera =
        camera.ok_or("It stands in no scene yet: give \"scene\", the footage that track_camera was used on.")?;
    let at = match (a["x"].as_f64(), a["y"].as_f64()) {
        (Some(x), Some(y)) => Some(app.footage_place(&camera, &clip, [x / 100.0, y / 100.0])?),
        (None, None) => None,
        _ => return Err("Give both x and y.".into()),
    };
    let stands = a["stands"].as_str().and_then(|s| STANDS.iter().find(|o| o.0 == s)).map(|o| o.1);
    let new = was.as_ref().is_none_or(|s| s.camera != camera);
    if new || at.is_some() || stands.is_some() {
        let stands = stands.unwrap_or_else(|| app.usual_stands(&camera, &clip));
        app.run(Command::Camera(CameraEdit::Place { clip: clip.clone(), camera, at, stands }))?;
    }
    let now = app.doc.project().clip(&clip).and_then(|c| c.placed.clone()).ok_or("It could not be placed.")?;
    let mut next = now.clone();
    let three = |v: &Value| Some([v[0].as_f64()?, v[1].as_f64()?, v[2].as_f64()?]);
    (next.position, next.rotation) =
        (three(&a["position"]).unwrap_or(now.position), three(&a["rotation"]).unwrap_or(now.rotation));
    next.size = a["width"].as_f64().unwrap_or(now.size);
    if next != now {
        app.run(Command::Camera(CameraEdit::Set(clip, Box::new(next))))?;
    }
    Ok(Did::Said(String::new()))
}

fn round(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// What get_clips says of a clip's camera and scene: never its path, which is thousands of letters.
pub fn row(c: &Clip, row: &mut Value) {
    if let Some(k) = &c.camera {
        row["camera"] = camera(k);
    }
    if let Some(s) = &c.placed {
        row["inScene"] = json!({
            "camera": s.camera, "position": s.position.map(round), "rotation": s.rotation.map(round), "width": s.size,
        });
    }
}

fn camera(k: &Camera) -> Value {
    json!({ "scene": k.id, "is": quality(k).0, "floorChosen": k.floor == Some(true) })
}
