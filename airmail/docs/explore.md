# Explore filters

[`airmail::explore`](../airmail/src/explore/mod.rs) translates a single chip
into a boolean query on the tags of one OSM object. From the `airmail`
workspace, try

```sh
cargo run --locked -p airmail --example explore
cargo run --locked -p airmail --example explore -- 'takeout & open_now'
cargo run --locked -p airmail --example explore -- 'museum | (climbing & sports_center)'
cargo run --locked -p airmail --example explore -- 'wheelchair_accessible & dairy_free_options & (pizza | pasta)'
cargo run --locked -p airmail --example explore -- 'school & catholic'
cargo run --locked -p airmail --example explore -- 'coffee & open_now'
```

With an expression, the example prints its canonical spelling to stderr and
the OSM query as JSON to stdout. With no expression it prints the vocabulary.

## Query contract

A chip uses canonical names or parser aliases from the
[dictionary](../airmail/dictionaries/explore.txt). Free-text classification
happens before this step. For example, the chip `climbing & sports_center`
expands to the following expression.

```json
{"all":[
  {"term":{"key":"sport","value":"climbing"}},
  {"any":[
    {"term":{"key":"leisure","value":"sports_centre"}},
    {"term":{"key":"leisure","value":"sports_hall"}}
  ]}
]}
```

- Parse one complete expression with `parse`. The operators are `&` (all)
  and `|` (any), in descending precedence. Parentheses allow either
  operation inside the other. For example, a museum can match the first
  query above without also being a sports facility. Keep that structure
  intact instead of enumerating combinations.
- Combine selected chips with `Expr::All`. A new suggestion cannot remove
  an earlier constraint.
- Unknown names, raw OSM tags, negation, malformed expressions and extra
  lines fail the entire parse. Limits per chip are 512 bytes, 16 terms and
  eight levels of parentheses. The parser cannot detect a valid expression
  that misinterpreted the user's words.
- Call `to_osm()` once, then use `matches_with_hours` on each POI or `evaluate`
  with a predicate lookup. Tag keys are exact. Values ignore ASCII case and surrounding whitespace.
  Semicolon lists work for sports, cuisines and specialties. Wheelchair and
  diet ratings require a single value. Missing data cannot establish a positive match.
  Do not combine a restaurant's tags with those of a nearby restroom.
- Use the same filter check for `vocabulary_text` and `Query::supported_by`.
  Call `filter.osm.supported_by(&supports_predicate)` to check every mapping.
  For example, `hospital` requires coverage of both `amenity=hospital` and
  `healthcare=hospital`, even though a place can match either one. Reject
  the chip if any alternative is unsupported. A supported query can still
  have zero local matches.

The example serializes the tree. App integration and pin filtering are
separate from the query library.
Airmail's
[`indexed_tags`](../airmail/src/index.rs) includes category pairs, cuisine
ancestors and diet tags. Arbitrary predicates such as `sport=climbing` and
`lit=yes` require a source that retains them. A flat list of required tags
cannot express the unions here. Candidate retrieval may also need raw-tag
verification for single-valued ratings.

## Absent keys

The `takeout` mapping accepts `takeaway=yes`, `takeaway=only`, or a fast food
place with no `takeaway` key. The third branch uses the dictionary syntax
`amenity=fast_food&!takeaway`. Its serialized form is

```json
{"all":[
  {"term":{"key":"amenity","value":"fast_food"}},
  {"term":{"missing":"takeaway"}}
]}
```

An explicit `takeaway=no` fails that branch. Absence can only be tested
against a source that preserves the key. A basemap that omits the column
cannot establish that a specific place lacks the tag. Missing-key tests
are restricted to dictionary alternatives with a positive condition.

## Opening hours

The dictionary uses `$open_now` and `$open_24_hours` to emit computed
predicates such as `{"term":{"opening_hours":"open_now"}}`. They stay in the
boolean tree so that `(coffee & open_now) | museum` leaves museums unrestricted.
`matches_with_hours` calls the supplied `hours` callback with the `HoursFilter`
and the complete, trimmed `opening_hours` string. The caller supplies the
place's local time for `open_now` and checks for continuous opening throughout
the week for `open_24_hours`. Return false for unparseable schedules. A missing
tag fails the predicate without calling the callback. Without a callback,
`matches` recognizes only a literal `24/7` for either filter.

## Maintaining the vocabulary

Edit [explore.txt](../airmail/dictionaries/explore.txt). The first name on
each line is canonical. Remaining names are parser aliases. The
right side lists alternate matches separated by spaces. Within one match,
join required tags with `&`. Use `@name` as an alternative to include an
earlier canonical entry's mapping. Only the bundled dictionary can use
these references. A trailing comment is a short description.
Group headings and source order determine the vocabulary listing.
[Tests](../airmail/tests/explore.rs) check all names, mappings and aliases.

- Regional cuisines inherit [Airmail's hierarchy](../airmail/dictionaries/cuisine_parents.txt).
  Cantonese counts as Chinese and Asian. Sushi alone does not imply Japanese.
- For a shopping-list item like “cheese”, consider `grocery_store`
  ([supermarkets](https://wiki.openstreetmap.org/wiki/Tag:shop%3Dsupermarket)
  and [grocers](https://wiki.openstreetmap.org/wiki/Tag:shop%3Dgrocery)).
  For “cheese shop”, use [`cheese_shop`](https://wiki.openstreetmap.org/wiki/Tag:shop%3Dcheese).
  The parser rejects a bare `cheese`
  identifier. Store categories cannot confirm inventory. Produce markets
  and general stores have their own filters.
- Shopping filters name destinations. For “paint, screws and a hammer”,
  prefer `hardware_store`. For “a paint store”, use `paint_store`. The parser
  rejects bare products such as `paint` and `shoes`. Preserve distinctions
  between [finished art](https://wiki.openstreetmap.org/wiki/Tag:shop%3Dart)
  and [craft supplies](https://wiki.openstreetmap.org/wiki/Tag:shop%3Dcraft),
  and between [kitchen showrooms](https://wiki.openstreetmap.org/wiki/Tag:shop%3Dkitchen)
  and [housewares](https://wiki.openstreetmap.org/wiki/Tag:shop%3Dhouseware).
- Keep activities and venues composable. [Climbing](https://wiki.openstreetmap.org/wiki/Tag:sport%3Dclimbing)
  can be outdoors. `sports_center` covers centers and sports halls, while
  [`sports_field`](https://wiki.openstreetmap.org/wiki/Tag:leisure%3Dpitch)
  includes courts. [Lighting](https://wiki.openstreetmap.org/wiki/Key:lit)
  may be part-time. This filter cannot say whether lights are on now.
- [Diet](https://wiki.openstreetmap.org/wiki/Key:diet) options accept
  `yes` and `only`. Exclusive filters require `only`. Vegan options count
  as vegetarian and dairy-free options. Only an exclusively vegan place
  inherits both exclusive filters. Lactose-free stays out of the vocabulary
  and never supplies evidence for dairy-free. A mapped option says nothing
  about cross-contact.
- [Wheelchair access](https://wiki.openstreetmap.org/wiki/Key:wheelchair)
  accepts `yes` or `designated`. Limited access has its own filter.
  [Restrooms](https://wiki.openstreetmap.org/wiki/Key:toilets:wheelchair),
  ramps and designated parking spaces are independent. The parking-space
  filter does not interpret numeric counts on a whole parking lot.
- [Tourism](https://wiki.openstreetmap.org/wiki/Key:tourism) covers lodging,
  sightseeing, public art, recreation and visitor services. A `hotel`
  search includes motels. Explicit `motel` searches require `tourism=motel`.
  Neither includes hostels or guest houses. Keep
  [individual pitches](https://wiki.openstreetmap.org/wiki/Tag:tourism%3Dcamp_pitch)
  separate from campgrounds and RV parks. Subdivide
  [information](https://wiki.openstreetmap.org/wiki/Tag:tourism%3Dinformation)
  into offices or visitor centers, maps, boards and guideposts. An
  unclassified sign or route marker cannot identify a visitor center.
- [Religion](https://wiki.openstreetmap.org/wiki/Key:religion) and
  [denomination](https://wiki.openstreetmap.org/wiki/Key:denomination)
  describe the mapped institution. Combine the same affiliation with
  `school`, `hospital`, `place_of_worship` or another place type.
  An explicit [Catholic denomination](https://wiki.openstreetmap.org/wiki/Tag:denomination%3Dcatholic)
  also satisfies `christian`, even if the broader tag is missing. Two of
  the 31 Catholic schools in the Washington extract had this pattern.
  A bare `denomination=orthodox` requires a matching religion to distinguish
  Christian and Jewish affiliations. Names and building types supply no
  evidence of affiliation.
- Provider types and [medical specialties](https://wiki.openstreetmap.org/wiki/Key:healthcare:speciality)
  can be combined. `drugstore` includes [chemists](https://wiki.openstreetmap.org/wiki/Tag:shop%3Dchemist)
  and pharmacies. `prescription_filling` requires a pharmacy and
  [explicit dispensing](https://wiki.openstreetmap.org/wiki/Key:dispensing).

## Coverage snapshot

The local OpenStreetMap extracts were `planet-261109.osm.pbf` and
`washington-261109.osm.pbf`. Full-file frequency scans informed selection.
The diet vocabulary covers vegan, vegetarian, halal, kosher, gluten-free
and dairy-free. Together these accounted for 86% of the recorded `yes` and
`only` diet tags worldwide. Dairy-free was rare as a direct tag, but the
vegan implication raised Washington matches for `dairy_free_options`
from 15 to 465. Dish filters use cuisine tags independently of diet.

For a separate estimate of coverage on named features, count each trimmed
tag value on nodes, ways and relations with a `name` key. Count a hit if
the value has a direct dictionary alternative. For `tourism=information`,
require a supported `information` subtype. The world sample used every
32nd PBF block counting the header as block 1. Washington used every data
block. These frequencies measure vocabulary coverage, without deduplicating
objects or estimating user search recall.

| Key | World sample | Washington |
| --- | ---: | ---: |
| amenity | 359,373 / 367,586 (97.8%) | 51,540 / 53,062 (97.1%) |
| shop | 181,899 / 195,381 (93.1%) | 31,734 / 33,960 (93.4%) |
| tourism | 70,805 / 72,336 (97.9%) | 12,247 / 12,640 (96.9%) |

Secondary tags are often sparse. Of 19,825 Washington sports pitches in
the audit, 19,092 had a sport and 2,605 had a lighting value, including
negative values. Running the translator against raw Washington objects,
including unnamed ones, gave the following counts.

| Expression | Matching objects |
| --- | ---: |
| `tennis & sports_field & lit` | 478 |
| `climbing & sports_center` | 41 |
| `wheelchair_accessible & museum` | 28 |
| `restaurant & wheelchair_accessible & vegan_options` | 50 |
| `restaurant & accessible_restroom` | 112 |
| `grocery_store` | 1,310 |
| `cheese_shop` | 7 |
| `thrift_store & clothing_store` | 78 |
| `hardware_store` | 737 |
| `paint_store` | 186 |
| `hotel` | 1,764 |
| `motel` | 567 |
| `school & catholic` | 31 |
| `place_of_worship & catholic` | 270 |
| `campground` | 2,307 |
| `individual_campsite` | 9,740 |
| `visitor_center` | 262 |
