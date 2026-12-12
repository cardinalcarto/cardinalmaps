All files in this directory are copied verbatim from the Valhalla repo,
because Git has no way of defining a partial submodule.

They come from `proto/descriptors/` at the `3.9.1` tag,
which is the Valhalla version Valinor is pinned to (see `docs/routing.md`).
When updating, copy every file from that directory at the new tag
and update the tag named here.

Four fields (and one enum) are ours and have to be added again after copying.
In `trip.proto`, `TripLeg.IntersectingEdge.valinor_wheelchair_access` (field 1000)
carries directional wheelchair access for the optional
`node.intersecting_edge.valinor_wheelchair_access` trace attribute.

The remaining fields are in `options.proto`.

- `Options.valinor_leg_details` (field 1000),
  which carries the request option of the same name from the front to Tyr
  (see `docs/osrm-leg-details.md`);
- `Options.valinor_live_traffic` (field 1001),
  which the front sets for a request with the `auto_traffic` costing when the router has
  a live traffic extract, and which lets the request read live traffic
  (see "Live traffic" in `docs/routing.md`);
- `Costing.Options.valinor_control_delays` (field 1000, `optional`), with its enum
  `Costing.Options.ValinorControlDelays`,
  the auto costing option of the same name (see `valinor-sif`'s `control_delay` module).
  It has presence so that a request can say `off`:
  one that says nothing takes its router's default.
Valinor's own fields are numbered from 1000, clear of mainline's,
so a message with one still decodes in mainline, which keeps fields it doesn't know.

The Valhalla source is available at https://github.com/valhalla/valhalla,
and is available under the MIT license.
