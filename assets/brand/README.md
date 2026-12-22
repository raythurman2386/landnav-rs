# LANDNAV MAPS — brand assets

Cartographic identity for `landnav-rs`, shared with the `landnav-maps` project so
the Rust core and the full publishing pipeline carry the same mark. The palette
and typography follow the landnav-maps interactive viewer and paper sheets: warm
map paper, near-black ink, one signal-red accent, muted gold details, an editorial
serif wordmark, and quiet monospaced map readouts.

## Files

| File | Size | Use |
| --- | --- | --- |
| `landnav-logo.svg` / `.png` | 2000 × 2000 | Primary stacked logo: survey-seal emblem + wordmark |
| `landnav-mark.svg` / `.png` | 1024 × 1024 | Emblem-only app icon / avatar / favicon source |
| `landnav-banner.svg` / `.png` | 2560 × 1440 (16:9) | README, docs, and social hero banner |

SVG is the editable master; PNG is rendered from it. The map sheet in the banner
is a fictional sample (“Raven Ridge”) drawn as vector contours, not a real
navigational product or an area config shipped by this repo.

## Palette

| Token | Hex | Notes |
| --- | --- | --- |
| Ink | `#1C1A17` | Wordmark, dark panel, emblem field |
| Paper | `#F2ECDF` | Logo field, banner display text |
| Paper deep | `#E7DFCD` | Logo field gradient, seal band |
| Signal red | `#B03A2E` | North-arrow half, summit pin, rules and markers |
| Map gold | `#DFBA69` | Dark-panel kicker and accents |
| Deep gold | `#B4892F` | Paper-side accent |
| Muted ink | `#49443C` | Tagline and secondary paper text |

## Type

- Display serif: **P052** (URW Palladio / Palatino family)
- Sans: **Open Sans**
- Mono readouts: **JetBrainsMono Nerd Font**

Fallback stacks are embedded in each SVG (Palatino / Georgia, Arial / Liberation
Sans, Liberation Mono) so the files remain portable on machines without those
fonts.

## Notes

- Keep clear space of at least one compass-tick band around the primary logo.
- On dark backgrounds, use the full emblem (its paper seal band stays visible).
  Do not drop the ink wordmark onto a dark field without its paper background;
  use the banner lockup or place the primary logo on a paper-coloured panel.
- The emblem’s north arrow points to grid north; the split arrow is the core
  mark, so it should not be rotated, recoloured, or split across the two halves.
- The README banner is served from `assets/brand/landnav-banner.png`; the logo
  and mark are available for docs, slides, and future CLI/web surfaces.
