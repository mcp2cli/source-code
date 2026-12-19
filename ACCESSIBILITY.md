# Accessibility

We want mcp2cli and its docs to work for everyone, including people who use a screen reader,
a keyboard only, magnification, high contrast or reduced motion. For the website we aim for
[WCAG 2.2](https://www.w3.org/TR/WCAG22/) level AA. We have not had a formal audit, and we list
the gaps we know about below.

## Report a barrier

Open an [accessibility issue](https://github.com/mcp2cli/source-code/issues/new?template=accessibility.yml).
Tell us what you were trying to do and what got in the way. You do not need to know the cause or
the WCAG rule. You do not have to share anything about yourself or a disability.

## The command line

- **No colour needed.** Command output is plain text, and no meaning depends on colour.
  Debug logs on a terminal colour the level name, which is also written as a word. Set
  `NO_COLOR=1` to turn that off.
- **No spinners or redrawn lines.** Output is written line by line, so a screen reader or a
  braille display can follow it.
- **Structured output.** `--json` (or `--output ndjson`) gives the same results in a form that is
  easy to filter or pass to another tool.
- **No forced prompts.** `--non-interactive` fails instead of asking, and `--input-json` supplies
  the answers up front.
- **More time.** `--timeout <SECONDS>` changes the limit for an operation; `0` removes it.
- **Help as text.** Every command has `--help`, and `mcp2cli man install` installs a man page.

Text that comes from an MCP server is shown as the server sent it. If that text is the problem,
please report it to the server's authors too.

## The website

<https://mcp2cli.dev> has light and dark themes and page landmarks, and its icon buttons have text
labels. All docs are also plain Markdown in [`docs/`](docs/).

Known gaps:

- The terminal demo on the home page keeps the <kbd>Tab</kbd> key while its menu has focus, so
  keyboard users cannot tab past it.
- The demo's typing animation ignores the "reduce motion" setting.
- There is no "skip to content" link.
- The first visit always uses the dark theme, even if your system asks for light.

## For contributors

- Do not use colour, position or a symbol as the only way to show something.
- Keep errors in words: what failed, and what to do next.
- On the site, check that a change works with the keyboard alone and at 200 % zoom, and respect
  `prefers-reduced-motion`.
- Give images alternative text, and write link text that makes sense on its own.
