// Prints mainline's GraphTile::GetSpeed with live traffic records, as reference values for
// Valinor's `select_speed_live` (valhalla-graphtile, `predicted_speeds`).
//
// Usage:
//   live_speed <tile_dir> <traffic.tar>
//
// `tile_dir` is `valhalla-graphtile/fixtures/andorra-tiles-with-traffic` (tile 0/3015 with
// predicted, constrained, and free flow speeds on some edges), and `traffic.tar` is a writable
// COPY of `valhalla-graphtile/fixtures/andorra-traffic.tar`: each record under test is written
// into the mapped extract, where mainline reads it, as a traffic writer would.
//
// Output, one line per record and per call:
//   record <hex bits> <speed_valid> <closed> <closed(0)> <closed(1)> <closed(2)> <overall kph>
//          <get_speed(0)> <get_speed(1)> <get_speed(2)> <IsClosed>
//   live <hex bits> <edge> <flow mask> <seconds of week> <is truck> then, for each
//          seconds_from_now of `kFromNow`, <kph>:<flow sources>
#include <valhalla/baldr/graphconstants.h>
#include <valhalla/baldr/graphreader.h>
#include <valhalla/baldr/traffictile.h>

#include <boost/property_tree/ptree.hpp>

#include <cstdint>
#include <cstdio>
#include <vector>

using namespace valhalla::baldr;

namespace {

uint64_t record(uint64_t overall,
                uint64_t s1,
                uint64_t s2,
                uint64_t s3,
                uint64_t b1,
                uint64_t b2,
                uint64_t c1 = 0,
                uint64_t c2 = 0,
                uint64_t c3 = 0,
                uint64_t incidents = 0) {
  return overall | s1 << 7 | s2 << 14 | s3 << 21 | b1 << 28 | b2 << 36 | c1 << 44 | c2 << 50 |
         c3 << 56 | incidents << 62;
}

const uint64_t kFromNow[] = {0, 1, 600, 1800, 3599, 3600, 7200};

} // namespace

int main(int argc, char** argv) {
  if (argc != 3) {
    fprintf(stderr, "usage: live_speed <tile_dir> <traffic.tar>\n");
    return 1;
  }
  boost::property_tree::ptree pt;
  pt.put("tile_dir", argv[1]);
  pt.put("traffic_extract", argv[2]);
  // Writable, so that records can be stored through the map mainline reads.
  GraphReader reader(pt, nullptr, false);
  auto tile = reader.GetGraphTile(GraphId(3015, 0, 0));
  if (!tile || !tile->get_traffic_tile()()) {
    fprintf(stderr, "no tile or no traffic tile\n");
    return 1;
  }
  auto* stored = reinterpret_cast<volatile uint64_t*>(tile->get_traffic_tile().speeds);

  const uint64_t U = UNKNOWN_TRAFFIC_SPEED_RAW;
  std::vector<uint64_t> records = {
      0,                                  // no data
      record(16, 16, U, U, 255, 0),       // 32 kph over the whole edge, as feeds write it
      record(1, 1, U, U, 255, 0),         // 2 kph
      record(126, 126, U, U, 255, 0),     // 252 kph, the maximum
      record(0, 0, U, U, 255, 0),         // closed
      record(0, 0, U, U, 100, 0),         // closed, with a partial first breakpoint
      record(U, 5, 5, 5, 100, 200),       // overall unknown
      record(2, 2, 2, 2, 0, 200),         // no first breakpoint: no data
      record(5, 5, U, U, 128, 0),         // the first half covered
      record(5, U, 5, U, 100, 255),       // the middle covered
      record(5, U, U, 5, 100, 200),       // the end covered
      record(8, 4, 12, U, 100, 255),      // two segments
      record(10, 5, 10, 20, 80, 170),     // three segments
      record(10, 10, 0, 10, 100, 200),    // a closed second segment
      record(10, 10, 10, 10, 100, 200, 1, 63, 1), // congestion 63 on the second segment
      record(10, 0, U, U, 255, 0),        // a closed first segment under a valid overall speed
      record(10, U, U, U, 100, 200),      // valid overall speed, nothing covered
      record(20, 20, 0, 0, 100, 0),       // no second breakpoint, later speeds left at 0: 255/255
      record(20, 20, U, 0, 100, 0),       // ... with the second marked unknown: 355/255
      record(20, U, 5, U, 100, 50),       // breakpoints out of order: a negative share
      record(40, 40, 40, 40, 254, 254, 63, 63, 63, 1),
      record(40, 40, 40, 40, 1, 2),
  };
  // Arbitrary bit patterns (xorshift64).
  uint64_t x = 0x9e3779b97f4a7c15ull;
  for (int i = 0; i < 16; ++i) {
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    records.push_back(x);
  }

  // Edges 0, 7, and 42 have predicted, constrained, and free flow speeds; edge 1 has none.
  const uint32_t edges[] = {0, 1, 7, 42};
  const uint32_t masks[] = {0, 7, 8, 9, 10, 12, 14, 15};
  // No time, night, day, and a later day.
  const uint64_t times[] = {kInvalidSecondsOfWeek, 3600, 43200, 3 * 86400 + 80000};

  for (uint64_t bits : records) {
    for (uint32_t i : edges) {
      stored[i] = bits;
    }
    const auto* first = tile->directededge(edges[0]);
    const volatile TrafficSpeed& live = tile->trafficspeed(first);
    printf("record %016llx %d %d %d %d %d %u %u %u %u %d\n", (unsigned long long)bits,
           live.speed_valid(), live.closed(), live.closed(0), live.closed(1), live.closed(2),
           live.get_overall_speed(), live.get_speed(0), live.get_speed(1), live.get_speed(2),
           tile->IsClosed(first));
    for (uint32_t i : edges) {
      const auto* de = tile->directededge(i);
      for (uint32_t mask : masks) {
        for (uint64_t t : times) {
          // The truck cap only matters to the edge's own speed, so two masks cover it.
          for (int truck = 0; truck < ((mask == 0 || mask == 15) ? 2 : 1); ++truck) {
            printf("live %016llx %u %u %llu %d", (unsigned long long)bits, i, mask,
                   (unsigned long long)t, truck);
            for (uint64_t from_now : kFromNow) {
              uint8_t sources = 0;
              uint32_t kph = tile->GetSpeed(de, mask, t, truck, &sources, from_now);
              printf(" %u:%u", kph, sources);
            }
            printf("\n");
          }
        }
      }
    }
  }
  for (uint32_t i : edges) {
    stored[i] = 0;
  }
  return 0;
}
