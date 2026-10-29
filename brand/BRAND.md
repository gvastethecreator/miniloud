# MINILOUD brand

## Idea

MINILOUD makes music loud without breaking it, and it shows the numbers to prove it.
The mascot is a small round creature with one big ear: it listens to what you play.

## Logo

| File | Use |
|---|---|
| `miniloud-logo.svg` | The creature and the "MINILOUD" letters. Default logo. |
| `miniloud-icon.svg` | The creature only: app and plugin icon, avatars, the about page. |
| `miniloud-icon-neutral.svg` | The creature with a neutral face: the about page while silent. |

- Both are white fills with black outlines. On dark surfaces the outline disappears into the
  background, which is intended. On light surfaces the outline carries the shape.
- The name is always uppercase: MINILOUD. The author is GVASTE (vendor name in hosts).
- Do not recolor, stretch, or retype the letters.
- The editor uses PNG renders of the SVGs (`crates/ui/assets/logo.png` 192 px tall,
  `icon.png` and `icon-neutral.png` 400 px tall) drawn with mipmaps, so they stay smooth when drawn small.
  After an SVG changes, render the PNGs again at the same heights.

## Color

| Role | Value | Notes |
|---|---|---|
| Surface | `#080808` | Editor background. |
| Text | `#E5E5E5` | Values and names. |
| Secondary | `#ADADAD` | Resting controls, descriptions. |
| Auxiliary | `#808080` | Labels, scales, units. |
| Separator | `#202020` | Rules and dividers. |
| Meter green / yellow / orange / red | `#54C87D` `#D5CD53` `#D99752` `#D65D54` | Meter fills only, in level order. Red means "over". |

Color never decorates. In the plugin the only color is the flat fill of the meters.

## Type

Inter (SIL Open Font License). The plugin embeds Latin-only subsets of Regular, Medium and SemiBold
with tabular digits (`crates/ui/assets/fonts`, license in `OFL.txt`).

## Interface language

1. Dark surface, light line work at a few intensities. No gradients or glow.
2. One grid. Space separates groups; the few rules are faint.
3. Controls are drawn: a fader is a line, ticks and a cap; a switch is a box that fills when on.
4. Show measured values: loudness, what it cost (reduction, peak, PLR), and levels.
5. Everything scales from one base size (700 x 496), so the window can grow without reflowing.
6. The mascot moves only on the about page.

## Voice

Short, exact, measurable. Say what the tool did in numbers ("-7.8 LUFS, 2.6 dB of reduction"),
not adjectives. No hype words.
