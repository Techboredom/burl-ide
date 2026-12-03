# Burl logo kit — "Log-end prompt"

A cut log end with a terminal prompt `>_` carved into it.

## Colors

| Name  | Hex       | Use                                   |
|-------|-----------|---------------------------------------|
| Amber | `#D9963F` | The disc (log end)                    |
| Ink   | `#14130F` | Prompt, growth rings (28% opacity), dark backgrounds |
| Bark  | `#1E1C18` | App-icon tile, wordmark on light      |
| Cream | `#F2EAD9` | Wordmark on dark                      |

Wordmark: Space Grotesk SemiBold (600), tracking −4%, lowercase. The SVGs
have the text converted to outlines, so the font doesn't need to be installed.
Space Grotesk is under the SIL Open Font License (see FONT-LICENSE-OFL.txt).

## Files

**svg/** (master files; scale to any size)
- `burl-mark.svg`: full mark with growth rings. Use at 64 px and up.
- `burl-mark-simple.svg`: no rings and a heavier prompt. Use below 64 px.
- `burl-mark-mono-black.svg` / `-mono-white.svg`: one-color versions; the prompt is a transparent cut-out.
- `burl-lockup-on-dark.svg` / `-on-light.svg`: mark + wordmark.
- `burl-lockup-mono-black.svg` / `-mono-white.svg`: one-color lockups.
- `burl-wordmark-on-dark.svg` / `-on-light.svg`: wordmark only.
- `burl-app-icon.svg`: rounded dark tile with the mark.
- `burl-og-image.svg`: 1200×630 social preview card.

**png/**: renders of the above (mark 16–1024 px, app icon 512/1024, lockups 1200 px wide, social card).

**web/**: drop these into your site's root:
- `favicon.ico` (16/32/48), `favicon.svg`, `apple-touch-icon.png` (180, full-bleed; iOS rounds the corners itself), `icon-192.png`, `icon-512.png`, `site.webmanifest`
- `head-snippet.html`: the `<link>` / `<meta>` tags to paste into `<head>`.

## Usage notes
- Keep clear space around the mark of at least ¼ of its diameter.
- Don't recolor the disc, stretch the mark, or place the full-color mark on amber or mid-brown backgrounds. Use the mono version there.
- Below 64 px, use the simple mark; the rings turn to mush at small sizes.
