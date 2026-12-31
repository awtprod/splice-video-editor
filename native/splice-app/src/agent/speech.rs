//! The tools that work with what is said ([`crate::speech`]): files are transcribed on this
//! computer, their text is read, and words are found, corrected, cut out, written as captions or
//! put together into a new cut.

use std::ops::Range;
use std::sync::Arc;

use serde_json::{Value, json};
use splice_model::Time;
use splice_speech::captions::{LETTERS, LINES, SPEED, Shape};
use splice_speech::find;
use splice_speech::models::{MODELS, PLACE};
use splice_speech::{Word, models};

use super::change::short;
use super::schema::{choice, flag, list, number, object, seconds, text, whole};
use super::tools::{ASKS, Did, ENDS, Kind, Measure, Offer, Tool, at, media_of, one_line, secs, time_of};
use crate::app::SpliceApp;
use crate::commands::Command;
use crate::speech::heard::{Doubt, Gone, Said, time};
use crate::speech::{Do, LANGUAGES, MOST_QUOTES, Quote, Window, found, quoted};

type Run = Result<Did, String>;

/// The most a page of a transcript has, in letters.
const PAGE: usize = 18_000;
/// A phrase ends at a pause this long, ms, or after so many words.
const APART: u32 = 500;
const PHRASE: usize = 24;

/// Why no tool deletes transcripts.
const DELETES: &str =
    "takes what the user corrected by hand from every project with the file, and no Undo brings it back";

pub(super) fn offered(what: &Do) -> Offer {
    match what {
        Do::Transcribe { .. } | Do::Language(_) => Offer::Tool("transcribe"),
        Do::Fetch(_) | Do::Use(_) | Do::UseFile(_) => Offer::Tool("get_speech_model"),
        Do::Cut { .. } | Do::CutSelected => Offer::Tool("cut_words"),
        Do::Captions { .. } => Offer::Tool("captions_from_speech"),
        Do::Correct { .. } => Offer::Tool("correct_word"),
        Do::Quotes { .. } => Offer::Tool("add_quotes"),
        Do::Delete(_) | Do::DeleteAll => Offer::No(DELETES),
        Do::Cancel => ENDS,
        Do::Show(_) | Do::Close => ASKS,
    }
}

pub fn tools() -> Vec<Tool> {
    let words = || text("The words as they are said, one after another.");
    let near = || seconds("About when, if they are said more than once.");
    let of = || text("A media item's id: its own transcript, in the times of its file. Not given: the timeline.");
    let stretch = |more: Vec<(&str, Value)>, required: &[&str]| {
        let mut fields = vec![
            ("words", words()),
            ("near", near()),
            ("from", seconds("Or all words from here")),
            ("to", seconds("to here.")),
        ];
        fields.extend(more);
        object(&fields, required)
    };
    let spoken: Vec<&str> = [FOUND_OUT].into_iter().chain(LANGUAGES.iter().map(|l| l.0)).collect();
    let ids: Vec<&str> = MODELS.iter().map(|m| m.id).collect();
    vec![
        Tool {
            name: "transcribe",
            kind: Kind::Beside,
            about: "Turns speech into text on the user's computer: minutes of work for a long recording. Then read_transcript reads it. again: over what is there, but for the user's corrections. It says so if a speech model is missing.",
            schema: object(
                &[
                    (
                        "media",
                        list(
                            text("A media item's id."),
                            1,
                            200,
                            "These items; not given: all that is heard on the timeline.",
                        ),
                    ),
                    ("again", flag("Also what has a transcript already.")),
                    ("language", choice(&spoken, "What is spoken, from now on, if found out wrongly.")),
                ],
                &[],
            ),
            run: transcribe,
            says: |p, a| {
                let of = if a["media"].is_null() { "on the timeline".into() } else { in_items(p, &a["media"]) };
                let mut said = format!("Transcribe what is said {of}");
                if a["again"] == true {
                    said += ", also over the transcripts that are there (your corrections stay)";
                }
                match a["language"].as_str() {
                    None => {}
                    Some(FOUND_OUT) => said += "; from now on the language is found out",
                    Some(l) => said += &format!("; {} is taken for the language from now on", language(l)),
                }
                said
            },
        },
        Tool {
            name: "get_speech_model",
            kind: Kind::Files,
            about: "Chooses the speech model, and fetches it from the internet once if the user agrees (another program cannot, and is told where the user can): english (190 MB, the usual one), languages (190 MB, 99 languages), quick (148 MB, more mistakes), best (574 MB, slow). Or one in a file.",
            schema: object(
                &[
                    ("model", choice(&ids, "Which.")),
                    ("file", text("Or whisper.cpp's own model file on this computer, its whole path.")),
                ],
                &[],
            ),
            run: |app, a| {
                if let Some(file) = a["file"].as_str() {
                    for_tool(app, Do::UseFile(file.trim().into()))?;
                    return Ok(Did::Measuring(Measure::Speech));
                }
                let m = models::named(a["model"].as_str().unwrap_or_default()).ok_or("There is no such model.")?;
                // (Until it is there, the model that was used so far stays the one.)
                if app.run(Command::Speech(Do::Use(m.id))).is_ok() {
                    return Ok(Did::Said("It is there, and used from now on.".into()));
                }
                if app.outside() {
                    return Err(NO_MODEL.into());
                }
                for_tool(app, Do::Fetch(m.id))?;
                Ok(Did::Measuring(Measure::Speech))
            },
            says: |_, a| match models::named(a["model"].as_str().unwrap_or_default()) {
                _ if a["file"].is_string() => {
                    format!("Check the speech model in {} and use it", super::files::shown(&a["file"]))
                }
                Some(m) => format!(
                    "Use the speech model “{}”. If it is not there yet, fetch its {} MB from {PLACE} into Splice's settings folder",
                    m.name,
                    m.megabytes()
                ),
                None => "Fetch a speech model".into(),
            },
        },
        Tool {
            name: "read_transcript",
            kind: Kind::Look,
            about: "What is said, a phrase to a line: its start and end in seconds, then its words. What is quiet or cut out has no line. Read it to know a recording and to choose what stays.",
            schema: object(
                &[
                    ("media", of()),
                    ("from", seconds("Only what is after this.")),
                    ("to", seconds("Only what is before this.")),
                    ("word_times", flag("Each word with its own start and end.")),
                    ("skip", whole(0, 1_000_000, "To go on: as the last answer says.")),
                ],
                &[],
            ),
            run: read_transcript,
            says: |_, _| "Read what is said".into(),
        },
        Tool {
            name: "find_words",
            kind: Kind::Look,
            about: "Where words are said, each time with what is said around them.",
            schema: object(&[("words", words()), ("media", of())], &["words"]),
            run: find_words,
            says: |_, a| format!("Look for “{}”", short(a["words"].as_str().unwrap_or_default())),
        },
        Tool {
            name: "correct_word",
            kind: Kind::Beside,
            about: "Writes a word in the transcript differently, everywhere it was heard so or only near one time: a name that was misheard. The sound stays.",
            schema: object(
                &[
                    ("word", text("As it is in the transcript.")),
                    ("write", text("What it should be.")),
                    ("near", near()),
                    ("over", flag("Also where it was corrected before, by the user or by you: that is lost.")),
                    ("media", of()),
                ],
                &["word", "write"],
            ),
            run: correct_word,
            says: |p, a| {
                let t = |v: &Value| one_line(&short(v.as_str().unwrap_or_default()));
                let where_ = match (a["near"].as_f64(), a["media"].is_null()) {
                    (None, _) => "wherever it was heard so".into(),
                    (Some(_), true) => format!("where it is said nearest to {}", at(p, &a["near"])),
                    (Some(s), false) => format!("where it is said nearest to {s:.1} s in"),
                };
                let of = if a["media"].is_null() { String::new() } else { format!(" {}", in_items(p, &a["media"])) };
                let over = if a["over"] == true { ", also over what was corrected before" } else { "" };
                format!("Write “{}” for “{}” in the transcript{of}, {where_}{over}", t(&a["write"]), t(&a["word"]))
            },
        },
        Tool {
            name: "cut_words",
            kind: Kind::Change,
            about: "Cuts words out of the timeline, and closes the gaps, on every track that ripples; what is said before and after stays whole. Give all cuts in one call, in the times as they are now. For a sentence said twice, a mistake, a section. The pauses in a passage go with it.",
            schema: object(
                &[
                    ("cuts", list(stretch(vec![], &[]), 1, 500, "What goes.")),
                    (
                        "with_others",
                        flag(
                            "Also where somebody else's word on another track, or a clip without a transcript, loses a part.",
                        ),
                    ),
                ],
                &["cuts"],
            ),
            run: cut_words,
            says: |p, a| {
                let all: &[Value] = a["cuts"].as_array().map_or(&[], Vec::as_slice);
                let one = |c: &Value| match c["words"].as_str() {
                    Some(w) if c["near"].is_number() => {
                        format!("“{}” nearest to {}{}", short(w), at(p, &c["near"]), between(p, c))
                    }
                    Some(w) if c["from"].is_number() || c["to"].is_number() => {
                        format!("“{}”{}", short(w), between(p, c))
                    }
                    Some(w) => format!("“{}”", short(w)),
                    None => format!("what is said from {} to {}", at(p, &c["from"]), at(p, &c["to"])),
                };
                let mut said = all.iter().take(NAMED).map(one).collect::<Vec<_>>().join(", ");
                if all.len() > NAMED {
                    said += &format!(" and {} more passages", all.len() - NAMED);
                }
                let others = if a["with_others"] == true { ", also where somebody else is heard" } else { "" };
                format!("Cut out {said}{others}")
            },
        },
        Tool {
            name: "remove_fillers",
            kind: Kind::Change,
            about: "Cuts “um” and “uh” out of the timeline, and with repeats also what is said twice in a row (the last time stays). Says what went, and lists what may be meant (“you know”, a phrase said again differently) for you to judge and cut with cut_words.",
            schema: object(
                &[
                    ("repeats", flag("Also what is said twice in a row, word for word.")),
                    ("only_list", flag("Change nothing: only list them.")),
                ],
                &[],
            ),
            run: remove_fillers,
            says: |_, a| {
                let what = if a["repeats"] == true {
                    "“um”, “uh” and what is said twice"
                } else {
                    "“um” and “uh”"
                };
                if a["only_list"] == true { format!("Look for {what}") } else { format!("Cut out {what}") }
            },
        },
        Tool {
            name: "shorten_pauses",
            kind: Kind::Change,
            about: "Makes the pauses between words on the timeline shorter. Those over 10 s, or in which something else is heard or shown (laughter, a title, another clip), stay unless asked for.",
            schema: object(
                &[
                    ("longer_than", number(0.2, 60.0, "Seconds: which ones.")),
                    ("to", number(0.0, 10.0, "Seconds: what is left of each. 0.3 to 0.5 sounds natural.")),
                    ("with_sounds", flag("Also those over 10 s or in which something is heard or shown.")),
                ],
                &["longer_than", "to"],
            ),
            run: shorten_pauses,
            says: |_, a| {
                let n = |v: &Value| v.as_f64().unwrap_or(0.0);
                let others = if a["with_sounds"] == true {
                    ", also those over 10 s and those with a title, another clip or a sound in them"
                } else {
                    ""
                };
                format!("Shorten pauses over {:.1} s to {:.1} s{others}", n(&a["longer_than"]), n(&a["to"]))
            },
        },
        Tool {
            name: "captions_from_speech",
            kind: Kind::Change,
            about: "Writes captions of what is said on the timeline, broken at sentences and pauses. They replace those that are there, unless told to keep them. Do it after the cutting.",
            schema: object(
                &[
                    (
                        "letters",
                        whole(
                            LETTERS.0 as i64,
                            LETTERS.1 as i64,
                            "In a line; 42 unless given, about 20 for an upright film.",
                        ),
                    ),
                    ("lines", whole(LINES.0 as i64, LINES.1 as i64, "In a caption; 2 unless given.")),
                    ("speed", number(SPEED.0, SPEED.1, "Letters read in a second at most; 20 unless given.")),
                    ("fillers", flag("Write “um” and “uh” too.")),
                    ("keep", flag("Keep the captions that are there.")),
                    ("from", seconds("Only from here")),
                    ("to", seconds("to here.")),
                ],
                &[],
            ),
            run: captions,
            says: |p, a| {
                let said = format!("Write captions of what is said{}", between(p, a));
                match p.captions.iter().flatten().count() {
                    0 => said,
                    _ if a["keep"] == true => format!("{said}, beside those that are there"),
                    _ => format!("{said}, in place of those that are there from the first new one to the last"),
                }
            },
        },
        Tool {
            name: "add_quotes",
            kind: Kind::Change,
            about: "Builds a cut from what is said: takes passages out of media items by their words and puts them on V1 and A1 one after another, in the order given.",
            schema: object(
                &[
                    (
                        "quotes",
                        list(
                            stretch(vec![("media", text("The item's id."))], &["media"]),
                            1,
                            MOST_QUOTES,
                            "The passages, by their words or by times in the item.",
                        ),
                    ),
                    ("at", seconds("Where on the timeline, making room; not given: at its end.")),
                ],
                &["quotes"],
            ),
            run: add_quotes,
            says: |p, a| {
                let n = a["quotes"].as_array().map_or(0, Vec::len);
                let of = if n == 1 { "a passage".into() } else { format!("{n} passages") };
                let to = if a["at"].is_number() { format!("at {}", at(p, &a["at"])) } else { "at the end".into() };
                format!("Put {of} of what is said on the timeline, {to}")
            },
        },
    ]
}

/// The words a call is about.
enum Of {
    Timeline(Arc<Said>),
    Item(crate::speech::jobs::Source, Vec<Word>, usize),
}

impl Of {
    fn words(&self) -> &[Word] {
        match self {
            Of::Timeline(s) => &s.words,
            Of::Item(_, w, _) => w,
        }
    }
}

fn of(app: &mut SpliceApp, media: &Value) -> Result<Of, String> {
    if media.is_null() {
        let said = app.said_now()?;
        if said.words.is_empty() {
            return Err(app.nothing_said(&said));
        }
        return Ok(Of::Timeline(said));
    }
    let id = media_of(app.doc.project(), media)?.pop().ok_or("Name a media item.")?;
    let (source, t, shift) = app.transcript_now(&id)?;
    let long = app.doc.project().media_by_id(&id).map_or(Time::ZERO, |m| m.duration);
    let (words, first) = crate::speech::part(&t.words, shift, long);
    if words.is_empty() {
        return Err("Nobody says anything in it.".into());
    }
    Ok(Of::Item(source, words, first))
}

fn stamp(ms: u32) -> f64 {
    f64::from(ms) / 1000.0
}

/// Some words with what is said around them.
fn around(words: &[Word], r: &Range<usize>) -> String {
    let near = |r: Range<usize>| find::text(&words[r]);
    let before = near(r.start.saturating_sub(5)..r.start);
    format!("{before} *{}* {}", near(r.clone()), near(r.end..(r.end + 5).min(words.len()))).trim().to_string()
}

/// The words an entry names: a phrase, near a time if one is given, or all between two times.
fn named(words: &[Word], a: &Value) -> Result<Range<usize>, String> {
    let number = |v: &Value| v.as_f64().map(|s| (s * 1000.0).max(0.0));
    let Some(phrase) = a["words"].as_str() else {
        let (Some(from), Some(to)) = (number(&a["from"]), number(&a["to"])) else {
            return Err("Give the words, or from and to.".into());
        };
        let middle = |w: &Word| f64::from(w.from + w.to) / 2.0;
        let first = words.partition_point(|w| middle(w) < from);
        let last = words.partition_point(|w| middle(w) < to);
        if last <= first {
            return Err(format!("No word is said from {} s to {} s.", a["from"], a["to"]));
        }
        return Ok(first..last);
    };
    let found = find::phrase(words, phrase);
    let (from, to) = (number(&a["from"]).unwrap_or(0.0), number(&a["to"]).unwrap_or(f64::INFINITY));
    let found: Vec<_> = found
        .into_iter()
        .filter(|r| f64::from(words[r.end - 1].to) > from && f64::from(words[r.start].from) < to)
        .collect();
    let short = short(phrase);
    match (found.as_slice(), number(&a["near"])) {
        ([], _) => {
            Err(format!("“{short}” is not said there in these words. read_transcript has them as they were heard."))
        }
        ([one], _) => Ok(one.clone()),
        (all, Some(near)) => {
            let far = |r: &Range<usize>| (f64::from(words[r.start].from) - near).abs();
            Ok(all.iter().min_by(|a, b| far(a).total_cmp(&far(b))).expect("some").clone())
        }
        (all, None) => {
            let at: Vec<String> = all.iter().take(20).map(|r| stamp(words[r.start].from).to_string()).collect();
            Err(format!("“{short}” is said {} times, at {} s. Say near which.", all.len(), at.join(", ")))
        }
    }
}

/// What another program is told, which never fetches one.
const NO_MODEL: &str = "Splice has no speech model for this yet, and only the user can fetch one: in Splice's window, in the Text panel, under More, “Speech model and language…”. Ask them to press Fetch there, then call this again.";

/// (No code of a language.)
const FOUND_OUT: &str = "automatic";

fn language(id: &str) -> &str {
    LANGUAGES.iter().find(|l| l.0 == id).map_or(id, |l| l.1)
}

/// How many cuts a question names one by one.
const NAMED: usize = 12;

/// The time a call is about, where it gives one.
fn between(p: &splice_model::ValidProject, a: &Value) -> String {
    match (a["from"].is_number(), a["to"].is_number()) {
        (false, false) => String::new(),
        (true, false) => format!(" from {} on", at(p, &a["from"])),
        (false, true) => format!(" until {}", at(p, &a["to"])),
        (true, true) => format!(" from {} to {}", at(p, &a["from"]), at(p, &a["to"])),
    }
}

fn in_items(p: &splice_model::ValidProject, media: &Value) -> String {
    format!("in {}", super::craft::items(p, media))
}

/// Begins a job that is a tool's own. (The user's windows stay as they are, and so does what waits in
/// them: who asks here is told that a model is missing.)
fn for_tool(app: &mut SpliceApp, what: Do) -> Result<(), String> {
    app.speech.for_tool = true;
    let did = app.run(Command::Speech(what));
    app.speech.for_tool = false;
    did
}

fn transcribe(app: &mut SpliceApp, a: &Value) -> Run {
    let media = media_of(app.doc.project(), &a["media"])?;
    let before = app.prefs.speech.language.clone();
    if let Some(l) = a["language"].as_str() {
        app.run(Command::Speech(Do::Language((l != FOUND_OUT).then(|| l.into()))))?;
    }
    let did = for_tool(app, Do::Transcribe { media, again: a["again"] == true });
    let lacks = std::mem::take(&mut app.speech.lacks_model);
    // (It is there for the call that comes once a model is.)
    if did.is_err() && a["language"].is_string() {
        app.run(Command::Speech(Do::Language(before)))?;
    }
    did?;
    if lacks {
        if app.outside() {
            return Err(NO_MODEL.into());
        }
        return Err("There is no speech model yet. Call get_speech_model, which asks the user: english, unless another language is spoken.".into());
    }
    Ok(Did::Measuring(Measure::Speech))
}

fn read_transcript(app: &mut SpliceApp, a: &Value) -> Run {
    let of = of(app, &a["media"])?;
    let words = of.words();
    let number = |v: &Value| v.as_f64().map(|s| s * 1000.0);
    let (from, to) = (number(&a["from"]).unwrap_or(0.0), number(&a["to"]).unwrap_or(f64::INFINITY));
    // (Of several tracks each phrase says whose it is.)
    let track = |i: usize| match &of {
        Of::Timeline(s) => Some(s.clips[s.of[i].clip as usize].track),
        Of::Item(..) => None,
    };
    let many = (1..words.len()).any(|i| track(i) != track(0));
    let mut phrases: Vec<Range<usize>> = Vec::new();
    for i in 0..words.len() {
        match phrases.last_mut() {
            Some(p)
                if words[i].from < words[i - 1].to.saturating_add(APART)
                    && !(p.len() >= 5 && find::ends_sentence(&words[i - 1].text))
                    && (p.len() < PHRASE || words[i].glued)
                    && track(i) == track(i - 1) =>
            {
                p.end = i + 1;
            }
            _ => phrases.push(i..i + 1),
        }
    }
    phrases.retain(|r| f64::from(words[r.end - 1].to) > from && f64::from(words[r.start].from) < to);
    let skip = a["skip"].as_u64().unwrap_or(0) as usize;
    let mut out = String::new();
    let mut next = skip;
    for r in phrases.iter().skip(skip) {
        let mut line = format!("{:.2}-{:.2} ", stamp(words[r.start].from), stamp(words[r.end - 1].to));
        if let Some(t) = track(r.start).filter(|_| many) {
            line += &format!("[{t}] ");
        }
        if a["word_times"] == true {
            for w in &words[r.clone()] {
                line += &format!("{}({:.2}-{:.2}) ", w.text, stamp(w.from), stamp(w.to));
            }
        } else {
            line += &find::text(&words[r.clone()]);
        }
        if out.len() + line.len() > PAGE {
            break;
        }
        out.push_str(line.trim_end());
        out.push('\n');
        next += 1;
    }
    let mut v = json!({ "transcript": out });
    if next < phrases.len() {
        v["goOnWith"] = json!({ "skip": next });
    }
    if let Of::Timeline(s) = &of
        && !s.missing.is_empty()
    {
        v["notTranscribed"] = s.missing.iter().take(20).map(|m| m.1.name.clone()).collect::<Vec<_>>().into();
    }
    Ok(Did::Said(v.to_string()))
}

fn find_words(app: &mut SpliceApp, a: &Value) -> Run {
    let of = of(app, &a["media"])?;
    let words = of.words();
    let found = find::phrase(words, a["words"].as_str().unwrap_or_default());
    let rows: Vec<Value> = found
        .iter()
        .take(200)
        .map(|r| json!({ "from": stamp(words[r.start].from), "to": stamp(words[r.end - 1].to), "said": around(words, r) }))
        .collect();
    Ok(Did::Said(json!({ "times": found.len(), "found": rows }).to_string()))
}

fn correct_word(app: &mut SpliceApp, a: &Value) -> Run {
    let of = of(app, &a["media"])?;
    let words = of.words();
    let (word, write) = (a["word"].as_str().unwrap_or_default(), a["write"].as_str().unwrap_or_default());
    let mut found = find::phrase(words, word);
    if found.iter().any(|r| r.len() != 1) || found.is_empty() {
        return Err(format!(
            "“{}” is not a word of the transcript. Correct one word at a time, as it is written there.",
            short(word)
        ));
    }
    if a["near"].is_number() {
        found = vec![named(words, &json!({ "words": word, "near": a["near"] }))?];
    }
    let mut all = Vec::new();
    let mut kept = Vec::new();
    for r in &found {
        let i = r.start;
        // (The signs beside it stay.)
        let was = &words[i].text;
        let end = was.trim_end_matches(|c: char| !c.is_alphanumeric()).len();
        let text = if write.ends_with(|c: char| c.is_alphanumeric()) {
            format!("{write}{}", &was[end..])
        } else {
            write.into()
        };
        let (source, word) = match &of {
            Of::Timeline(s) => (s.sources[s.of[i].source as usize].clone(), s.of[i].word as usize),
            Of::Item(source, _, first) => (source.clone(), first + i),
        };
        // (By hand most likely, and no Undo brings that back.)
        if a["over"] != true && app.speech.is_corrected(&source, word) {
            kept.push(stamp(words[i].from).to_string());
            continue;
        }
        all.push(Do::Correct { source, word, text });
    }
    let more = if kept.len() > 20 { ", …" } else { "" };
    kept.truncate(20);
    let kept = match kept.is_empty() {
        true => String::new(),
        false => format!(
            "Left as it is at {} s{more}: somebody has corrected the word there already. If that is to be written over, say over.",
            kept.join(", ")
        ),
    };
    if all.is_empty() {
        return Err(kept);
    }
    let n = all.len();
    for c in all {
        app.run(Command::Speech(c))?;
    }
    Ok(Did::Said(format!("Written so {n} time{}. {kept}", if n == 1 { "" } else { "s" }).trim_end().into()))
}

/// The most cuts of one call: each is told of.
const MOST_CUTS: usize = 500;

/// A cut in words: from when to when, what is said in it, the pauses that go along, what is cut that
/// nobody has transcribed, and the clips it removes entirely.
fn told(app: &SpliceApp, said: &Said, g: &Gone, lanes: &[splice_model::schema::TrackRef]) -> String {
    let text = find::text(&said.words[g.words.clone()]);
    let more = if text.chars().count() > 60 { "…" } else { "" };
    let text: String = text.chars().take(60).collect();
    let (others, own) = said.removed(app.doc.project(), g, lanes);
    let gone: Vec<String> = others.into_iter().chain(own).collect();
    let gone = if gone.is_empty() { String::new() } else { format!(" (removes {} entirely)", gone.join(", ")) };
    let text = if g.words.is_empty() { String::new() } else { format!(" “{text}{more}”") };
    let pause = |(from, to, what): (u32, u32, Option<Doubt>)| {
        let what = what.map(|d| format!(": {}", d.why(said))).unwrap_or_default();
        format!("{:.1} s after {:.2}{what}", stamp(to - from), stamp(from))
    };
    let pauses: Vec<String> = said.pauses_in(g).into_iter().map(pause).collect();
    let pauses =
        if pauses.is_empty() { String::new() } else { format!(" (with the pauses in it: {})", pauses.join(", ")) };
    let unheard = said.unheard(g.from, g.to, lanes);
    let unheard = match unheard.is_empty() {
        true => String::new(),
        false => format!(" (cuts {} too, which has no transcript)", unheard.join(", ")),
    };
    format!("{:.2}-{:.2}{text}{pauses}{unheard}{gone}", secs(g.from), secs(g.to))
}

fn all_told(app: &SpliceApp, said: &Said, cuts: &[Gone], lanes: &[splice_model::schema::TrackRef]) -> String {
    cuts.iter().map(|g| told(app, said, g, lanes)).collect::<Vec<_>>().join("; ")
}

/// Makes cuts, of which `about` are the words; what went, in the times before, and what did not.
fn take_out(app: &mut SpliceApp, said: &Said, cuts: &mut Vec<Gone>, about: &[Range<usize>]) -> Result<String, String> {
    said.locked(about)?;
    let more = cuts.len().saturating_sub(MOST_CUTS);
    cuts.truncate(MOST_CUTS);
    let lanes = said.lanes(about.iter().cloned());
    let went = all_told(app, said, cuts, &lanes);
    let ranges = cuts.iter().map(|g| (g.from, g.to)).collect();
    app.run(Command::Speech(Do::Cut { ranges, about: lanes }))?;
    let more = if more == 0 { String::new() } else { format!(" {more} more are left for another call.") };
    Ok(format!("Cut out, from-to in the times before: {went}.{more}"))
}

fn cut_words(app: &mut SpliceApp, a: &Value) -> Run {
    let of = of(app, &Value::Null)?;
    let Of::Timeline(said) = &of else { return Err("There is nothing to cut.".into()) };
    let mut which = Vec::new();
    for c in a["cuts"].as_array().into_iter().flatten() {
        which.push(named(&said.words, c)?);
    }
    which.sort_by_key(|r| r.start);
    let rate = app.doc.project().frame_rate;
    // What would take a part of somebody else's word, or of what nobody has transcribed, waits until
    // that is wanted. What is left so is somebody's word itself: the others are judged once more.
    let mut goes = which;
    let mut left: Vec<(Doubt, Range<usize>)> = Vec::new();
    loop {
        if a["with_others"] == true {
            break;
        }
        let lanes = said.lanes(goes.iter().cloned());
        let going = |i: usize| goes.iter().any(|r| r.contains(&i));
        let harm = |r: &Range<usize>| {
            let cuts = said.cuts_whole(std::slice::from_ref(r), rate);
            let over = cuts.iter().find_map(|g| said.harmed(g, &going, &lanes)).map(Doubt::Over);
            let unheard = || cuts.iter().find_map(|g| said.unheard(g.from, g.to, &lanes).into_iter().next());
            over.or_else(|| unheard().map(Doubt::Unheard))
        };
        let (harms, fine): (Vec<_>, Vec<_>) =
            goes.iter().map(|r| (harm(r), r.clone())).partition(|(doubt, _)| doubt.is_some());
        if harms.is_empty() {
            break;
        }
        left.extend(harms.into_iter().filter_map(|(doubt, r)| Some((doubt?, r))));
        goes = fine.into_iter().map(|(_, r)| r).collect();
    }
    left.sort_by_key(|(_, r)| r.start);
    // (A refusal is kept with the chat, and what is said is not: there it has times instead.)
    let refused = goes.is_empty();
    let row = |(d, r): (Doubt, Range<usize>)| {
        let at = |i: usize| stamp(said.words[i].from);
        match d {
            Doubt::Over(i) if refused => {
                let what = format!("a word at {} s on {} is said meanwhile and would be cut", at(i), said.track(i));
                format!("what begins at {} s: {what}", at(r.start))
            }
            d if refused => format!("what begins at {} s: {}", at(r.start), d.why(said)),
            d => format!("“{}”: {}", short(&find::text(&said.words[r])), d.why(said)),
        }
    };
    let left: Vec<String> = left.into_iter().map(row).collect();
    let left = match left.is_empty() {
        true => String::new(),
        false => format!("Not cut: {}. Name its words too, or say with_others.", left.join("; ")),
    };
    if goes.is_empty() {
        return Err(left);
    }
    let went = take_out(app, said, &mut said.cuts_whole(&goes, rate), &goes)?;
    Ok(Did::Said(format!("{went} {left}").trim_end().into()))
}

fn remove_fillers(app: &mut SpliceApp, a: &Value) -> Run {
    let of = of(app, &Value::Null)?;
    let Of::Timeline(said) = &of else { return Err("There is nothing to cut.".into()) };
    let p = app.doc.project().clone();
    let mut all = found(said, Window::Fillers);
    if a["repeats"] == true {
        all.extend(found(said, Window::Repeats));
    }
    all.sort_by_key(|f| (f.words.start, f.words.end));
    let (doubtful, sure): (Vec<_>, Vec<_>) = said.judged(&p, all).into_iter().partition(|f| f.1.is_some());
    let sure: Vec<Range<usize>> = sure.into_iter().map(|f| f.0).collect();
    let mut cuts = said.cuts(&sure, p.frame_rate);
    let mut out = String::new();
    if cuts.is_empty() {
        out += "None is said that surely is one.";
    } else if a["only_list"] == true {
        cuts.truncate(MOST_CUTS);
        out += &format!("These would go: {}.", all_told(app, said, &cuts, &said.lanes(sure.iter().cloned())));
        cuts.clear();
    } else {
        out += &take_out(app, said, &mut cuts, &sure)?;
    }
    if !doubtful.is_empty() {
        let rows: Vec<String> = doubtful
            .iter()
            .take(60)
            .map(|(words, doubt)| {
                let at = time(said.words[words.start].from);
                let now = at - cuts.iter().fold(Time::ZERO, |sum, g| sum + (at.min(g.to) - g.from).max(Time::ZERO));
                let why = doubt.as_ref().filter(|d| **d != Doubt::Meant).map(|d| format!(" ({})", d.why(said)));
                format!("{} {}{}", secs(now), around(&said.words, words), why.unwrap_or_default())
            })
            .collect();
        let more = doubtful.len().saturating_sub(rows.len());
        let more = if more > 0 { format!("; and {more} more") } else { String::new() };
        out += &format!(" Left for you to judge (at the times now): {}{more}.", rows.join("; "));
    }
    Ok(Did::Said(out))
}

fn shorten_pauses(app: &mut SpliceApp, a: &Value) -> Run {
    let of = of(app, &Value::Null)?;
    let Of::Timeline(said) = &of else { return Err("There is nothing to shorten.".into()) };
    let ms = |v: &Value| (v.as_f64().unwrap_or(0.0) * 1000.0).round() as u32;
    let (longer, to) = (ms(&a["longer_than"]), ms(&a["to"]));
    if to > longer {
        return Err("What is left of a pause cannot be longer than the pause.".into());
    }
    let (left, goes): (Vec<_>, Vec<_>) =
        said.pauses(app.doc.project(), longer).into_iter().partition(|p| p.1.is_some() && a["with_sounds"] != true);
    let note = match left.len() {
        0 => String::new(),
        n => {
            let row = |(p, d): &(find::Pause, Option<Doubt>)| {
                format!("{:.1} ({})", stamp(p.from), d.as_ref().map(|d| d.why(said)).unwrap_or_default())
            };
            let at: Vec<String> = left.iter().take(20).map(row).collect();
            let more = if n > at.len() { ", …" } else { "" };
            format!(" {n} stay, at (before): {}{more}.", at.join(", "))
        }
    };
    let words: Vec<Range<usize>> = goes.iter().map(|p| p.0.before - 1..p.0.before + 1).collect();
    let mut cuts = said.shorter(goes.iter().map(|p| &p.0), to, app.doc.project().frame_rate);
    if cuts.is_empty() {
        return Ok(Did::Said(format!("There is no such pause.{note}")));
    }
    let n = cuts.len().min(MOST_CUTS);
    let went = take_out(app, said, &mut cuts, &words)?;
    Ok(Did::Said(format!("Shortened {n} pause{}. {went}{note}", if n == 1 { "" } else { "s" })))
}

fn captions(app: &mut SpliceApp, a: &Value) -> Run {
    let p = app.doc.project().clone();
    let usual = Shape::default();
    let whole = |v: &Value, or: usize| v.as_u64().map_or(or, |n| n as usize);
    let shape = Shape {
        letters: whole(&a["letters"], usual.letters),
        lines: whole(&a["lines"], usual.lines),
        speed: a["speed"].as_f64().unwrap_or(usual.speed),
        hesitations: a["fillers"] == true,
    };
    let (from, to) = (time_of(&p, &a["from"])?, time_of(&p, &a["to"])?);
    let between =
        (from.is_some() || to.is_some()).then(|| (from.unwrap_or(Time::ZERO), to.unwrap_or(p.timeline_end())));
    app.run(Command::Speech(Do::Captions { shape, replace: a["keep"] != true, between }))?;
    Ok(Did::Said(String::new()))
}

fn add_quotes(app: &mut SpliceApp, a: &Value) -> Run {
    let mut quotes = Vec::new();
    let mut said = Vec::new();
    for q in a["quotes"].as_array().into_iter().flatten() {
        let id = media_of(app.doc.project(), &q["media"])?.pop().ok_or("Name a media item.")?;
        let of = of(app, &q["media"])?;
        let words = of.words();
        let r = named(words, q)?;
        let (from, to) = quoted(words, &r);
        said.push(find::text(&words[r]).chars().take(60).collect::<String>());
        quotes.push(Quote { media: id, from: time(from), to: time(to) });
    }
    let at = time_of(app.doc.project(), &a["at"])?;
    app.run(Command::Speech(Do::Quotes { quotes, at }))?;
    said.truncate(40);
    Ok(Did::Said(format!("Added: “{}”.", said.join("”, “"))))
}
