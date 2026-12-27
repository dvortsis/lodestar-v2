# Skins and palettes

Two independent choices, plus small ones:

| Choice | Decides | On `<html>` |
| --- | --- | --- |
| Skin (5) | Shape, corners, shadows, trim, headings, art of the frame | `data-skin` |
| Palette (light or dark of the skin, or one of 30) | All colors | `data-theme`, `data-scheme`, and the tokens as inline variables |
| Density (3) | Padding of rows | `data-density`, `--density-pad` |
| Text size (4) | Everything in `rem` | `data-font-scale`, `--font-scale` |
| Type icons, item counts | Shown or hidden | `data-type-icons`, `data-item-counts` |

Every skin works with every palette. A change is drawn at once, mounts nothing anew, and is kept in `localStorage`. Each key has its own fallback, so one bad value never breaks the others.

`applyAppearanceToDocument(loadAppearancePreferences())` must run **before** the first rendering.

## The five skins

| | Modern | '90s Retro | Minimalistic | Retro-Futuristic | Futuristic |
| --- | --- | --- | --- | --- | --- |
| Idea | Clean and focused | Neon arcade | Editorial, one thin line at a time | Front of a cassette deck | Glass over deep space |
| Control / panel corners | 8 / 12 px | 10 / 14 | 2 / 0 | 3 / 3 | 12 / 18 |
| Headings | Bold sans | Heavy italic | Serif | Capitals, wide spacing | Medium sans, small capitals in panels |
| Panels | Thin line, soft shadow | Glowing 2 px line | No box, only a line on top | Hard 2 px line, cut corner, label tab | Soft shadow, rim of light |
| Active section in the rail | Filled with the accent | Filled, glowing | Only a line at the left | Filled, with a red edge and a lamp | Gradient pill |
| Top bar | Plain | Sun and neon grid, 104 px high | Plain | Dashed edge and four stripes | Stars and a glow |
| Progress bar | Solid | Cyan to pink | Thin and grey | Segments | Gradient |
| Logo | `default` | `retro` | `default` | `retro` | `word` with a picture in the rail, else `default` |

The screenshots show each of them in light and dark.

## The 11 tokens of a palette

| Token | For |
| --- | --- |
| `--bg` | Canvas |
| `--surface` | Panels, cards, inputs |
| `--surface-alt` | Hover, wells, tracks of bars |
| `--border` | Lines and frames |
| `--text`, `--muted` | Main and secondary text |
| `--accent`, `--accent-text` | The main action, what is chosen, links. And the text on it |
| `--danger`, `--success`, `--warning` | Meaning only, never decoration |

From these the CSS mixes the rest, so don't set them in a palette: `--border-soft`, `--accent-soft`, `--accent-soft-text`, `--success-soft`, `--warning-soft`, `--danger-soft`, and `--control-border` (the border, or `--muted` where the border has less than 3:1 on the surface). The frame has its own set, which a skin may override: `--chrome-*`, `--rail-active-*`, `--search-*`, `--footer-*`.

All values are in `ui/skins.ts`, `ui/palettes.ts` and `tokens.json`.

Contrast: `text`, `muted`, the three status colors on `surface`, and `accent-text` on `accent` have at least 4.5:1. Frames of controls have at least 3:1. `npm run contrast` checks this for all 40 sets.

## Add your brand

`Brand` in `AppShell.tsx`:

```ts
const BRAND: Brand = {
  name: "Your App",
  logos: {
    dark:  { default: {src, width, height}, retro: {...}, word: {...} },  // for dark bars
    light: { default: {...}, retro: {...}, word: {...} },                 // for light bars
  },
  mark: { dark, light },                      // square, for the collapsed rail and phones
  railArt: {src, width, height},              // optional picture at the top of the rail
  tagline: ["Your line goes here.", "And a quieter one."],  // optional, '90s skin in very wide windows
};
```

- Only `default` is needed, in both versions. A logo made for a dark bar can't be read on a light one, so recolor it. Don't put a box or a white edge around it.
- Pictures have a transparent background. The logo is 58 px high, 44 in Minimalistic and 94 in '90s Retro. Use SVG, or twice the size.
- `railArt` is shown by Futuristic and Modern, and hidden in short windows, in the collapsed rail and by the other skins.
- The accent of Modern (orange) is the only color that looks like a brand. To use your own, change `accent` and `accentText` in the `light` and `dark` sets of the skin `modern`, then run `npm run contrast`.

## Add a palette

One line in `ui/palettes.ts`: id, name, scheme, then bg, surface, surfaceAlt, border, text, muted, accent, accentText, danger. Success and warning come from the scheme. Run `npm run contrast`.

## Add a skin

1. Add its entry with a light and a dark set to `SKINS` in `ui/skins.ts`, and its id to `SkinId`.
2. Add a block `:root[data-skin="your-skin"]` to `ui/styles/skins.css`. Start with the variables: corners, shadows, `--heading-*`, `--chrome-*`. Many skins need little more.
3. Add trim with pseudo-elements that ignore the pointer (`pointer-events: none`) and stay behind the content.
4. Add its banner to `ui/styles/home.css`.
5. Give the frame light values too, in the block "The left bar and the top bar in light colors". Otherwise the bars stay dark in a light palette.
6. Check: selected and focused states can be told apart from each other, the preview card in Settings looks like the skin, forced colors still work, and no size of a target became smaller.

What a skin may not do: move or hide a control, change a label, change what a color means, or need a branch in a component.

## Previews in Settings

The card of a skin shows a small frame in the skin's own colors, whatever is active now. The swatch of a palette shows its real colors on its own surface. What is chosen has a frame and a check mark, so color is not the only sign.
