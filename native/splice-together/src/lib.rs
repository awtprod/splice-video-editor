//! One project that several people, and AI agents, edit at the same time.
//!
//! One Splice window shares its project; the others join it. Everybody has the whole project, and
//! a playhead, a selection and an undo history of their own.
//!
//! - [`hub`]: the state that counts. It takes the changes in the order they come, lays each onto
//!   that state, passes on those that fit, and refuses the others with the reason. The window that
//!   shares the project is a member like any other, so nobody waits for it.
//! - [`seat`]: a member's side. What they do is seen at once and sent; what others do is laid under
//!   it. Where the two cannot both be, the hub's order decides, and the member is told.
//! - [`words`]: what the two say to each other, and what a change did in plain words.
//! - [`line`]: the encrypted line they say it over, and the invitation to it.
//! - [`session`]: a hub at work: its thread, its door, its members' lines; and joining one.
//!
//! What a change is, and when two go together, is [`splice_model::change`]'s.

pub mod hub;
pub mod line;
pub mod seat;
pub mod session;
pub mod words;
