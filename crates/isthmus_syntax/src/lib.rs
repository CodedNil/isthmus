//! Shared parsing for shader draws, `ShaderData` and program generation.
#![expect(clippy::wildcard_enum_match_arm, reason = "syn's syntax enums are non-exhaustive")]

pub mod derive;
pub mod program;
pub mod shader;
