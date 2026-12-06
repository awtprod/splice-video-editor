//! A clip's Inspector effects (`EffectFiltersBA`): write the two values calibration measured
//! byte for byte (`resolve/effects.py`; reading is [`super::importer::decode_effects`]).
//!
//! `EffectFiltersBA` is an envelope around a list of filters (field 1), each `{1: effect type,
//! 7: 0, 9: parameter slot...}`; a slot is `{1: parameter id, 3: {1: {2: double}}}` and an empty
//! slot is a parameter at its default. +6 dB on a sound clip is type 124 with slot 0 = parameter
//! 95 (decibels) and four empty slots after it; Position X is type 4 with slot 3 = parameter 40
//! (a fraction of the timeline width), three empty slots before it and eight after.

use super::blobs::Pb;
use super::codec::{CResult, CodecError, envelope, parse_envelope, pb_decode, pb_encode, pbb, pbi, unwrap};

pub const TRANSFORM: u64 = 4;
pub const COMPOSITE: u64 = 2;
pub const AUDIO_VOLUME: u64 = 124;
pub const POSITION_X: u64 = 40;
pub const POSITION_Y: u64 = 41;
pub const ZOOM_X: u64 = 42;
pub const ZOOM_Y: u64 = 43;
pub const OPACITY: u64 = 1;
pub const VOLUME_DB: u64 = 95;

/// effect type -> (slots in all, (parameter, slot)).
fn layout(kind: u64) -> Option<(usize, (u64, usize))> {
    match kind {
        AUDIO_VOLUME => Some((5, (VOLUME_DB, 0))),
        TRANSFORM => Some((12, (POSITION_X, 3))),
        _ => None,
    }
}

fn slot(pid: u64, value: f64) -> CResult<Vec<u8>> {
    let inner = pb_encode(&[(2, 1, Pb::Bytes(value.to_le_bytes().to_vec()))])?;
    pb_encode(&[pbi(1, pid), pbb(3, pb_encode(&[pbb(1, inner)])?)])
}

/// The whole `EffectFiltersBA` of a clip that had no effects, holding one parameter.
pub fn single(kind: u64, pid: u64, value: f64) -> CResult<Vec<u8>> {
    let (slots, (at_pid, at)) = layout(kind).ok_or_else(|| CodecError(format!("effect type {kind} is not written")))?;
    let mut fields = vec![pbi(1, kind), pbi(7, 0)];
    for index in 0..slots {
        fields.push(pbb(9, if pid == at_pid && index == at { slot(pid, value)? } else { Vec::new() }));
    }
    envelope(&pb_encode(&[pbb(1, pb_encode(&fields)?)])?, Some(2), None, "EffectFiltersBA")
}

/// `blob` with the first value of parameter `pid` of its one effect of type `kind` replaced,
/// everything else kept; an error when the blob is not that simple shape.
pub fn replace(blob: &[u8], kind: u64, pid: u64, value: f64) -> CResult<Vec<u8>> {
    let Some((version, _, _)) = parse_envelope(blob) else {
        return Err(CodecError("the effects are not an envelope".into()));
    };
    let mut top = pb_decode(&unwrap(blob, "EffectFiltersBA")?, "EffectFiltersBA")?;
    let effects: Vec<usize> = top.iter().enumerate().filter(|(_, f)| f.0 == 1).map(|(i, _)| i).collect();
    if top.len() != effects.len() || effects.len() != 1 {
        return Err(CodecError("the clip holds more than one effect".into()));
    }
    let body = top[effects[0]].2.bytes().unwrap_or_default().to_vec();
    let mut fields = pb_decode(&body, "the effect")?;
    let kinds: Vec<u64> = fields.iter().filter(|f| f.0 == 1).filter_map(|f| f.2.int()).collect();
    if kinds != [kind] || fields.iter().filter(|f| f.0 == 1).count() != 1 {
        return Err(CodecError("the clip holds another effect".into()));
    }
    let mut found = false;
    for s in fields.iter_mut() {
        if s.0 != 9 {
            continue;
        }
        let Some(raw) = s.2.bytes() else { continue };
        if raw.is_empty() {
            continue;
        }
        let param = pb_decode(raw, "an effect parameter")?;
        let ids: Vec<Option<u64>> = param.iter().filter(|f| f.0 == 1).map(|f| f.2.int()).collect();
        if ids == [Some(pid)] {
            if param.iter().map(|f| f.0).collect::<Vec<_>>() != [1, 3] {
                return Err(CodecError("the parameter is keyframed or holds more than one value".into()));
            }
            s.2 = Pb::Bytes(slot(pid, value)?);
            found = true;
        }
    }
    if !found {
        return Err(CodecError("the effect does not hold that parameter".into()));
    }
    top[effects[0]].2 = Pb::Bytes(pb_encode(&fields)?);
    envelope(&pb_encode(&top)?, version, None, "EffectFiltersBA")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_calibrated_effects_bytes() {
        let volume = single(AUDIO_VOLUME, VOLUME_DB, 6.0).unwrap();
        let payload = unwrap(&volume, "x").unwrap();
        let effects = super::super::importer::decode_effects(&payload).unwrap();
        assert_eq!(effects[0].kind, Some(AUDIO_VOLUME));
        assert_eq!(effects[0].params, vec![(VOLUME_DB, Some(6.0))]);
        let again = replace(&volume, AUDIO_VOLUME, VOLUME_DB, -3.0).unwrap();
        assert_eq!(again, single(AUDIO_VOLUME, VOLUME_DB, -3.0).unwrap());
        assert!(replace(&volume, TRANSFORM, POSITION_X, 0.1).is_err());
        let hex = |b: Vec<u8>| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        assert_eq!(hex(volume), "0000000200000020800a1d087c38004a0f085f1a0b0a091100000000000018404a004a004a004a00");
        assert_eq!(
            hex(single(TRANSFORM, POSITION_X, 200.0 / 1920.0).unwrap()),
            "000000020000002e800a2b080438004a004a004a004a0f08281a0b0a0911abaaaaaaaaaaba3f4a004a004a004a004a004a004a004a00"
        );
    }
}
