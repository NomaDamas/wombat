# wombat

Rust CLI that parses coding-agent session logs into a mirror directory of
normalized text, which the `minsync` CLI indexes and searches.

- MinSync is used only as an external binary (`minsync init|sync|query`); never
  link the `minsync` crate. Require minsync >= 0.7.5.
- All model inference and the model cache belong to im-not-llm (the `inl`
  daemon) — never add in-process inference or a Wombat-owned model cache, and
  never `env_clear()` a spawned `minsync`: it needs the inherited `HOME` /
  `INL_CACHE_DIR` to find the shared inl root and a running `inl serve`.
- Mirror files must be prefix-stable: new turns are only appended, so MinSync
  chunk hashes of existing content do not change. No volatile values in bodies.
- Strip tool-output dumps and system prompts in the parser, not downstream.
- Every mirror file records its source session path, session id and turn offsets.
- Code is the source of truth; do not trust prose docs over behavior.

## No Code Comments

- **Do not write code comments** (`//`, `/* */`, `#`, docblocks, inline explanations, section banners, change history, or `TODO` notes). Let clear names, small functions, and types speak for themselves.
- Put rationale, design context, and change history in commit messages or PR descriptions, never in source files.
- Only exception: machine-consumed directives strictly required by tooling or compilers (e.g., `#[allow(...)]`, `// SAFETY:` for Rust `unsafe`, license headers).
