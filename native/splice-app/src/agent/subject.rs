//! stub
use super::tools::Offer;
use crate::subject::SubjectEdit;
pub(super) fn offered(_: &SubjectEdit) -> Offer {
    Offer::Tool("magic_mask")
}
