# ADR 0003: Declarative YAML Recipes with Fallback Heuristic Extractor

- **Status**: Accepted
- **Date**: 2026-11-26
- **Context**: News portals change their HTML layout often. Selectors hardcoded in Rust would need a rebuild and redeploy for every layout change. For generic sites without a Recipe, the engine must still extract article content.
- **Decision**:
  1. **Declarative Recipe (YAML)**: per-Provider scraping rules (RSS endpoints, target patterns, title/content/author selectors, elements to drop) live in YAML files under `recipes/`.
  2. **Hot-reloading**: the engine reads `recipes/` at startup and on reload, so users can add Providers (e.g. `kompas.yaml`, `detik.yaml`, `bloomberg.yaml`) instantly without rebuilding.
  3. **Auto-Readability fallback**: when selectors don't match or no Recipe exists, the engine extracts content with a text-density readability heuristic.
- **Consequences**:
  - Adding and tuning Providers is flexible and open to contributors without Rust knowledge.
  - The readability extractor keeps extraction working when a Provider's layout changes before its Recipe is updated.
