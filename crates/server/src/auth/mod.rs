//! Sign-in: the sealed refresh token in `tgd_session` (ADR 20261101-38), device sessions
//! (ADR 20261220-52), and the identity checks shared by every Bearer-guarded route.

pub mod cookie;
pub mod endpoints;
pub mod google;
pub mod identity;
pub mod pairing;
pub mod tokens;
