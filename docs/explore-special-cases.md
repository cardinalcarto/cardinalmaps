# Explore prototype audit

The supervised examples and refinement judgments are synthetic. No user telemetry or human relevance study informed these choices.

## Take-out

The [vocabulary](../airmail/airmail/dictionaries/explore.txt) maps `takeout`, `take_out` (including “take-out” and “take out”) and `takeaway` to the same filter. It accepts any POI with `takeaway=yes` or `takeaway=only`. At the user's request it also accepts `amenity=fast_food` when the POI has **no takeaway key**. The first version included even `takeaway=no`. That case now fails, while the standalone Fast food chip still includes it. Untagged fast food can still be a false positive.

The dictionary-only `&!key` syntax requires absence alongside a positive tag on the same POI. The raw preview represents it as `{"term":{"missing":"takeaway"}}`. The model never emits that syntax. A missing column in a data source cannot establish absence on a POI. The [basemap producer](../planetiler-openmaptiles/src/main/java/org/openmaptiles/layers/Poi.java) omits `takeaway`, so the ranker leaves the count unknown. Actual pin filtering is still outside this prototype.

## Refinement priorities

[Refinement judgments](../airmail/airmail/dictionaries/explore_refinements.txt) contain 2,944 ordered preferences including a 23-item initial list, 25 group defaults and 487 individual rows. These control suggestions after a selection and on the empty sheet. They do not score typed searches. For example, restaurants omit Indoors while tennis includes it. An omitted candidate has little opportunity to surface.

- The model judge checked Washington co-occurrence and added, among others, drive-through banking and yoga at gyms. This establishes possible combinations, not user demand.
- After seeing the ranking test results I removed `dogs_allowed` from the shared Outdoors default. It was offered for dog parks. Individual park, beach, trailhead and other rows retain it. Outdoor destinations with only a group default can lose a useful option.
- After review I removed `free` from the Wi-Fi row and labeled the filter “No fee”. The predicate is about the place, not the price of internet access.
- After the first benchmark I tried blocking siblings in Sports, Facilities, Shopping, Medical specialties, Religious affiliation, Cuisines, Dishes, Diet and Lodging, with exceptions for specializations and thrift. That experiment also suppressed opposite indoor/outdoor choices and a redundant accessible restroom suggestion. **Removed** the whole block. It hid valid combinations and made a benchmark improvement look more meaningful than it was. No automatic OR expansion or “Also Greek” action was added.

### First revision using Washington data

Two supervised judges proposed changes in separate groups based on same-object semantics, without the evaluation scenarios. I reviewed them against the vocabulary and Washington OSM data. This pass added 115 rows and revised 102, reaching 335 individual rows. The changes leave the ranking formula and text classifier alone.

- Added outdoor access, water, seating, lighting and shelter choices. Trailhead gained No fee, Dogs allowed, Drinking water, Parking and Wheelchair accessible. They require evidence on the trailhead itself. A nearby parking lot or water source does not qualify. Washington had 874 trailheads, 80 with no fee and eight also tagged as parking. None matched the water, dog or wheelchair predicates. Those remain useful questions elsewhere but positive tags may be rare.
- Expanded cuisine subtypes, dietary and service options, secondhand goods, visitor amenities, sports facilities, transport accessibility, medical specialties and provider types. Preserved overlapping cuisines and shared service defaults after checking that real places supported those combinations. No new runtime exceptions for individual terms.
- Removed the reverse subway-to-train suggestion because it usually checked redundant station tagging. Removed the hospital and pediatrics prompts from Emergency room because a specialty on a hospital does not establish that its emergency department offers it.
- For a regional sanity check I extracted objects from `washington-261109.osm.pbf` with amenity, tourism, leisure, shop, sport or healthcare tags, plus trailheads, railway stations and subway entrances, beaches, cave entrances, hot springs, peaks, waterfalls and lakes. Across those 359,185 objects, 2,228 of 4,000 distinct directed filter pairs from individual and group rows narrowed a nonempty set and retained at least one object. Previously 1,891 of 3,461 did. The check omits hours and excludes self-pairs. It uses the raw tag predicates before ranking. Selection of objects, incomplete tagging and regional bias limit what can be inferred about other places.

### Second revision using the planet and OpenRouter

The [decision log](explore-refinement-audit.tsv) records 941 additions, 96 reviewed exclusions, 25 promotions of inherited Open now ahead of new 24-hour choices, and 11 removals. The matrix gained 152 individual rows. The app still reads static data. All model calls, score thresholds and editorial decisions were offline. No per-query code was added.

The [pair counter](../airmail/airmail_indexer/examples/explore_pairs.rs) evaluated the Explore predicates on individual nodes, ways and relations in `planet-261109.osm.pbf`. Each row gives the selected filter, a second filter and the number of objects matching both. The diagonal gives the denominator. Open now uses nonempty schedules as a proxy, and Open 24 hours uses literal 24/7. Explore accepts lists of tag values, so 18,901 objects matched Trailhead compared with 18,898 exact tag matches. Of these, 389 had a visitor map. Zero did in the Washington extract.

Four proposal passes each covered all 549 filters. Costs include retries and exclude the pilots and reviewers. The columns overlap. A candidate counted here had at least ten matches worldwide, narrowed the result and was absent from both the direct and inherited rows.

| Source in log | Proposal method | Cost | Candidates | Retained | Sole model proposal among retained |
| --- | --- | ---: | ---: | ---: | ---: |
| p | GPT-6 Luna with the full menu | $0.195 | 888 | 300 | 34 |
| q | Gemini 3.1 Flash Lite with the full menu | $0.387 | 1,371 | 357 | 19 |
| s | GPT-6 Luna with only observed intersections, excluding existing choices | $0.082 | 5,340 | 815 | 289 |
| f | Gemini 3.1 Flash Lite brainstorming short labels without a menu | $0.233 | 1,260 | 258 | 15 |

For free-form proposals I used exact label matches first and the local Explore classifier at 70% or higher for single labels. This step can misinterpret suggestions. Source `e` also supplied up to 32 common intersections per filter with at least 15 matches and 0.1% overlap. Thirty-three final additions came only from this source. The short menu had the best yield here. It also had the advantage of excluding existing choices. This comparison measures the whole procedure, not relative model quality.

Claude Haiku 5.5 scored the combined choices with worldwide counts. GPT-6 Luna Pro independently selected up to ten additions per context from shuffled labels without counts. Four contexts had no new candidates for this second review. Total reported usage including pilots and reviews was about $1.59. Only generic map labels and aggregate OSM statistics went into requests.

I required at least 0.2% overlap and a Haiku rating of 2 (worthwhile) or 3 (compelling) for new entries. These are screening choices, with no evidence that 0.2% guarantees enough local results. The log records the second reviewer's position when selected. At least one of the following also had to hold.

- Both reviewers selected the suggestion.
- A compelling rating had at least two sources, including the empirical source if applicable.
- At least two proposal passes supported it, with at least 100 matches and 1% overlap.

I reviewed the remaining combinations for intent and scope. For example, a hospital with an emergency department and a specialty does not establish that the specialty is available in the emergency department. A sports store can be refined by equipment specialty, while a sport search need not lead to shops. The log includes every exclusion at this stage. I kept existing direct priorities first, appended additions in the first reviewer's order and placed newly proposed 24-hour choices last. Ten existing direct choices had no matches and one preserved every result. I removed those direct entries. Shared defaults are unchanged and still account for 78 of the 4,930 directed pairs lacking a narrowing match on the planet.

On the full Washington extract, 469 of the 941 new pairs narrowed a nonempty set and retained a match. Online suggestions can still return zero results locally. The matrix cannot answer proximity questions such as whether a separately mapped restroom is near a trailhead.

## Ranking rules and constants

[Ranker](../airmail/airmail/src/explore/rank.rs) and [ranking tests](../airmail/airmail/tests/explore_rank.rs)

| Rule | Choice and tradeoff |
| --- | --- |
| Candidate generation | The initial row, direct rows, group rows, unresolved OR alternatives, profile and local destinations supply candidates. Unlisted filters are not exhaustively rescored on every refinement. Keep the largest prior when rows overlap so duplicated defaults do not win by repetition. |
| Context | A narrower selected predicate takes precedence over an implied parent when generating candidates. The actual expression retains both. This prevents reopening Food after picking Restaurant but can hide a useful parent suggestion. An OR resolved by another selection stops proposing its branches. Unrelated OR groups remain available. |
| Modifier priority | Diet, Hours, Service, Accessibility, Features, Medical specialties and Religious affiliation are secondary when a destination is present. Diet, Medical specialties, Service and Religious affiliation also outrank generic Hours, Accessibility and Features rows. This keeps a diet-first search from turning into gas stations after adding hours. It can underweight accessibility. |
| Explicit exceptions | Offer the matching `_only` specialization for a selected diet `_options` when present. Give unresolved ORs Open now and Wheelchair accessible as general choices. A remembered diet can reappear in Dining, Drinks, Cuisines and Dishes. These are optional chips. |
| Ordering | Zero-based row position i receives base / (1 + 0.06 × i). Bases are 1.0 initial/direct, 0.62 group, 1.4 OR branches, 0.75 general OR choices, 0.96 stricter diet, 0.78 remembered diet, 0.64 familiar destination, 1.1 repeated pair and 0.2 local fallback. Ties break by canonical spelling. |
| Time | Add 0.14 for coffee, breakfast and bakery from 05 through 10, brunch from 09 through 12, lighting and both hours filters from 19 through 05. Subtract 0.25 for breakfast and brunch from 15 through 23. Device hour, no sunlight, weekday, season or venue timezone model. No automatic hours selection. |
| Local score | Remove zero matches, refinements preserving every current result and duplicate subsets when measurable. For matching fraction p, add 0.35 × p × (1 − p). Subtract 0.22 for a candidate with unknown columns in an available viewport. In sparse areas two different intents can describe the same few objects. |
| Diversity and presentation | Subtract 0.16 per already shown member of a group. Explicit OR alternatives are exempt. At most ten options, labels no longer than 48 bytes. Default sentence case on IDs, with all display overrides in `label` including hours, abbreviations, No fee, sports venues, lighting, indoor/outdoor and exclusive diets. Other conjunctions use + and unions use “or”. These labels are English only. |
| Implication | Conservative recursive comparison of tag predicates plus 24-hour opening implying open now. No complete logical solver. Hidden duplicates may remain. |

## Results and reproducibility

- The [ranking scenarios](../airmail/airmail/tests/fixtures/explore_ranking.tsv) were authored by the same judge as the priorities, without seeing output. They use no history or inventory and retain the original sibling expectations.
- All 105 ranking scenarios had a desired filter among the top five. Seven also had a discouraged option in the first ten, leaving 98/105 meeting both checks. The seven contexts were thrift + clothing, Catholic school, tennis court, climbing center, indoor pool, pediatric doctor and accessible restroom. The earlier 105/105 included the removed sibling rule. The original expectations remain unchanged for auditability.

- A separate judge wrote [52 additional scenarios](../airmail/airmail/tests/fixtures/explore_refinement_review.tsv) from the vocabulary without seeing the matrix or outputs. Some contexts overlap the original scenarios. Both versions passed 46/52, with a desired top-five choice in 51 and a discouraged choice in six. The original score also stayed at 98/105. Neither set establishes better relevance. Treat both as regression data going forward.
- The first planet-based draft scored 97/105 and 43/52. I reviewed four new discouraged suggestions after seeing those results and left them out along with related cases. The decision log identifies these as fixture review. The final 98/105 and 46/52 are regression results after this review.
- Across 549 single-filter starts and 24 hours with no personal or local evidence, the ranker surfaced 370 distinct refinements, up from 276. At noon 78 starts had three or fewer choices, down from 150. At that hour 802 new pairs appeared across 372 starting filters. Total visible directed pairs rose from 3,272 to 3,796 because the ten-chip limit displaces some previous choices.

Run from the repository root.

```sh
cargo test --locked --manifest-path airmail/Cargo.toml -p airmail --test explore --test explore_rank
cargo run --locked --manifest-path airmail/Cargo.toml -p airmail --example evaluate_explore
cargo test --locked --manifest-path airmail/Cargo.toml -p airmail_indexer --example explore_pairs
cargo run --release --locked --manifest-path airmail/Cargo.toml -p airmail_indexer --example explore_pairs -- /mnt/maps/cardinal/planets/planet-261109.osm.pbf > /tmp/explore-pairs.tsv
```
