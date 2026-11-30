# Sublime Text Cremona syntax support

`cremona.sublime-syntax` is a native Sublime Text syntax definition for
`.cremona`, `.vv`, and `.vvt` files. It also matches scripts whose first line
contains `cremona`.

## Install

Copy the file into your Sublime Text `User` package:

```sh
cp cremona.sublime-syntax "$HOME/.config/sublime-text/Packages/User/"
```

On macOS use `~/Library/Application Support/Sublime Text/Packages/User/`; on
Windows use `%APPDATA%\Sublime Text\Packages\User\`.

Then open a Cremona file and, if needed, select
`View | Syntax | Cremona`.

## Notes

- Contexts cover nested `/* */` comments, `//` comments, normal and triple
  quoted strings, `$name` / `${expr}` interpolation, chars and lifetimes,
  numeric suffixes, attributes, contextual headers, operators, and builtins.
- Standard Sublime scope names are used so existing color schemes work without
  changes.
- This is highlighting only; it does not add completions or compilation.

Refer to the repository `LICENSE` before redistributing this file.
