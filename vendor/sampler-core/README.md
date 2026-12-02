# sampler-core

Shared, plugin-agnostic sample engine for the MPC CLAP plugin wave.
Full contract — API, semantics, `instrument.json` schema, shared Sample Pool
resolution rules and status codes — lives in the project README:
`../../README.md`. Key modules: `lib.rs` (Instrument/Engine/voices),
`manifest.rs` (JSON schema types), `pool.rs` (`SamplePool::resolve`),
`paths.rs` (bundle-path discovery via /proc/self/maps).
