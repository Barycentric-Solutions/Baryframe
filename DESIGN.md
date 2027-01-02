# Baryframe Visual & UI Design Specification

Baryframe's repository graphics (`docs/assets/`) and workstation UI follow the **Barycentric Solutions Design System v1**. GitHub strips custom CSS from Markdown, so the repo surface pairs disciplined Markdown typography with self-contained SVG components in `docs/assets/`. GitHub SVGs cannot load external fonts; stacks name the design fonts first and fall back to system faces in the same roles.

## 1. Two Registers, One System

1. **Shell register** (hero banner, social preview, empty/welcome card): one retro poster moment per view — `night` frame, the full two-body Barycentric orbit diagram (shared barycenter cross between the gold primary and orange secondary bodies), the 4-band stripe (brick / orange / gold / sage), Archivo Black display headline, and a hard offset print shadow.
2. **Dense technical body register** (workstation chrome, dialogs, diagrams, documentation): warm-paper hierarchy, crisp 1.5px borders, no drop shadows on body cards, accents held to roughly 10% of visual share, status words in `ink`.

## 2. Locked Color Tokens

| Token | Hex | Role |
| :--- | :--- | :--- |
| `night` | `#131E22` | Top brand band |
| `night_divider` | `#26383F` | Structural divider on `night` |
| `on_night` | `#F2E6CE` | Wordmark and headline on `night` |
| `on_night_muted` | `#C9C0AD` | Secondary text on `night` |
| `paper_read` | `#FFFDF8` | Primary reading ground |
| `surface` | `#FAF4E6` | Panels, modal titlebars, section headers |
| `ground` | `#F2E6CE` | Poster backdrop, held-state summary |
| `formula_fill` | `#E6E2DA` | Quiet status bars, digest well |
| `ink` | `#20343B` | Body prose, major borders, primary CTA fill |
| `ink_muted` | `#55646A` | Eyebrows, timestamps, telemetry |
| `hairline` | `#857C66` | Interactive control borders |
| `hairline_soft` | `#D9CBB0` | Non-interactive internal dividers |
| `cobalt` | `#1F4FBF` | Links, active accents |
| `gold` | `#E2B44B` | Primary body, held pill fill (text in `ink`) |
| `orange` | `#DE703C` | Secondary body, leading eyebrow dot, stripe band 2 |
| `sage` | `#5D7650` | Secondary button outline, settled borders, stripe band 4 |
| `brick` | `#B64F42` | Error edge, stop action, stripe band 1 |
| `glass` | `#86B2B8` | Running/awake indicators on `night` |

## 3. Typography & Brand Restraint

* **Font roles:** Archivo Black (display headlines only), IBM Plex Sans (prose, semibold uppercase pills/actions), IBM Plex Mono (tracked uppercase eyebrows, hashes, telemetry).
* **Logo once per view:** the full two-body orbit mark appears on the hero banner only. Section headers, diagrams, and the colophon omit it and use the two-body eyebrow dots (orange + gold).
* **Text must fit by geometry:** banner and diagram text is sized with margin inside its frame at phone width, without relying on `textLength`. Changed banner artwork ships under a new filename so caches cannot keep serving the old version.

## 4. UI Safety Invariants

1. **Dual unchecked manager gates (private beta / next alpha):** both authorization checkboxes start unchecked on every preview, manager switch, or edit; the create/reauthorize action stays disabled until the human ticks them.
2. **Full 64-character SHA-256 digest:** manager digests are never truncated.
3. **Mutually exclusive send/stop:** one action slot renders send when idle and stop while working.
