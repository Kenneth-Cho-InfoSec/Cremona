# Zed Cremona syntax support

This directory is a Zed language extension. It uses a small Tree-sitter
grammar in `tree-sitter-cremona/` and highlights it with `highlights.scm`.

## Install as a dev extension

1. In Zed, open the command palette and run `zed: install dev extension`.
2. Select this `editors/zed` directory (not the grammar subdirectory).
3. Open a `.cremona`, `.vv`, or `.vvt` file.

Zed fetches the grammar from the repository declared in `extension.toml` and
compiles `tree-sitter-cremona/src/parser.c` automatically. The generated
parser is committed, so no Node.js or `tree-sitter` CLI is needed on the user
machine.

Before using this from a branch that has not been pushed, change the grammar
entry in `extension.toml` to a local clone URL/revision, for example:

```toml
[grammars.cremona]
repository = "file:///absolute/path/to/cremona"
rev = "your-local-commit"
path = "editors/zed/tree-sitter-cremona"
```

Since `rev = "main"` is used by default, push the grammar files to `main`
before installing on another machine.

## Files

- `extension.toml` — extension metadata and grammar source.
- `languages/cremona/config.toml` — file suffixes, shebang detection,
  comments, brackets, and indentation defaults.
- `languages/cremona/highlights.scm` — theme capture rules.
- `languages/cremona/brackets.scm` and `outline.scm` — bracket matching and
  symbol outline rules.
- `tree-sitter-cremona/` — grammar source plus generated parser files.

If you change `grammar.js`, regenerate the parser from that directory with
`tree-sitter generate --abi 14` and commit `src/parser.c`, `src/grammar.json`,
and `src/node-types.json`.

This is highlighting and editing support only; it does not provide a Cremona
language server. Refer to the repository `LICENSE` before redistributing.
