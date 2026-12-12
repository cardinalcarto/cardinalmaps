# Matching history

The app and replay keep every fix younger than 20 seconds and the first arrival
in each older five-second clock interval. A fix expires at 300 seconds. At 1 Hz
this gives 76 fixes once the window fills. Clock intervals keep the approach to
a junction stable as the newest fixes change. A gap over ten seconds resets the
window before sampling. The 300-fix cap still applies to bursts.

## Seattle simulations

Mean milliseconds per match in a desktop release build over 296 full windows
per trace, alternating strategies on the same fixes. These timings exclude
the Flutter bridge. Phone performance remains unmeasured.

| Trace | 300 s dense | 300 s sparse | 600 s sparse |
| --- | ---: | ---: | ---: |
| Highway | 5.83 | 1.90 | 3.77 |
| City | 7.42 | 3.86 | 8.43 |
| City with 90 s stops | 4.62 | 2.60 | 4.90 |

Across 36 two-minute stops at 12 intersections, four runs with 30 seconds
of history had at least three consecutive matches over 10 m from the route.
Neither five-minute strategy had any. Both gave the same first sustained
departure times on 12 simulated wrong turns. These measure match geometry.
Actual reroutes also depend on navigation state and timers.

## When the approach is missing

A separate navigation session check repeated the four problematic stops
with all five sample offsets. With approach history, none of the 20 runs
had three consecutive off-route decisions while stopped. An 11-second GPS
gap just before the stop produced 12 such runs. The dense five-minute
baseline also failed in two of the four cases. Using raw fixes during the
stop avoided these runs. Before changing match selection, test a real wrong
turn followed by a stop and verify that navigation still detects it.
