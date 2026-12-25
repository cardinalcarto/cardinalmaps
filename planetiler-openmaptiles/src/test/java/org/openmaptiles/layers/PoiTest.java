package org.openmaptiles.layers;

import static com.onthegomap.planetiler.TestUtils.newPoint;
import static org.junit.jupiter.api.Assertions.assertEquals;

import com.onthegomap.planetiler.FeatureCollector;
import com.onthegomap.planetiler.geo.GeometryException;
import com.onthegomap.planetiler.reader.SimpleFeature;
import com.onthegomap.planetiler.reader.SourceFeature;
import com.onthegomap.planetiler.reader.osm.OsmElement;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import org.junit.jupiter.api.Assertions;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;
import org.openmaptiles.OpenMapTilesProfile;

class PoiTest extends AbstractLayerTest {

  private SourceFeature feature(boolean area, Map<String, Object> tags) {
    return area ? polygonFeature(tags) : pointFeature(tags);
  }

  private static List<Long> ids(FeatureCollector features) {
    List<Long> ids = new ArrayList<>();
    features.forEach(feature -> ids.add(feature.getId()));
    return ids;
  }

  private static SourceFeature cafeWithOsmId(Map<String, Object> extraTags) {
    Map<String, Object> tags = new HashMap<>(Map.of("amenity", "cafe", "name", "Ritual"));
    tags.putAll(extraTags);
    return SimpleFeature.createFakeOsmFeature(newPoint(0, 0), tags, OpenMapTilesProfile.OSM_SOURCE, null, 123,
      List.of(), new OsmElement.Info(1, 0, 0, 3, "mapper"));
  }

  @Test
  void testCardinalPoiId() {
    var features = process(cafeWithOsmId(Map.of("cardinal:poi_id", "42", "cardinal:version", "7")));
    assertEquals(List.of(42L), ids(features));
    // The version comes from the tag, not the element metadata.
    assertFeatures(14, List.of(Map.of("cardinal:version", 7)), features);
    // Without a valid poi_id, the feature has neither an ID (rather than its OSM ID) nor a version.
    for (var tags : List.<Map<String, Object>>of(Map.of("cardinal:version", "7"),
      Map.of("cardinal:poi_id", "not a number", "cardinal:version", "7"))) {
      features = process(cafeWithOsmId(tags));
      assertEquals(List.of(0L), ids(features));
      assertFeatures(14, List.of(Map.of("cardinal:version", "<null>")), features);
    }
  }

  @Test
  void testKeepsTagKeys() {
    assertFeatures(14, List.of(Map.of(
      "addr:street", "Valencia St",
      "addr:postcode", "94110",
      "brand:wikidata", "Q123",
      "diet:vegan", "yes"
    )), process(pointFeature(Map.of(
      "amenity", "cafe",
      "name", "Ritual",
      "addr:street", "Valencia St",
      "addr:postcode", "94110",
      "brand:wikidata", "Q123",
      "diet:vegan", "yes"
    ))));
  }

  @Test
  void exploreKeepsOriginalAnswersAtSearchZoom() {
    var source = cafeWithOsmId(Map.of(
      "cardinal:poi_id", "42", "takeaway", "no", "outdoor_seating", "yes", "indoor", "no",
      "service:bicycle:repair", "yes", "healthcare:speciality", "general;paediatrics",
      "opening_hours", "Mo-Fr 10:00-16:00", "note", "ignore", "cardinal:explore", "spoof"));
    assertFeatures(14, List.of(Map.of(
      "cardinal:explore", 1, "takeaway", "no", "outdoor_seating", "yes", "cardinal:indoor", "no",
      "service:bicycle:repair", "yes", "healthcare:speciality", "general;paediatrics",
      "opening_hours", "Mo-Fr 10:00-16:00", "note", "<null>")), process(source));
  }

  @Test
  void explorePreservesTheStyleAndLowerZoomAttributes() {
    var features = process(pointFeature(Map.of("railway", "station", "name", "Central", "cardinal:poi_id", "9",
      "indoor", "yes", "lit", "yes", "opening_hours", "24/7")));
    assertFeatures(12, List.of(Map.of("indoor", 1, "opening_hours", "24/7",
      "cardinal:explore", "<null>", "cardinal:indoor", "<null>", "lit", "<null>")), features);
    assertFeatures(14, List.of(Map.of("indoor", 1, "cardinal:indoor", "yes", "lit", "yes",
      "cardinal:explore", 1)), features);
  }

  @Test
  void testKeepsPlaceCardTags() {
    var tags = Map.<String, Object>of(
      "contact:phone", "+1-206-524-0204",
      "contact:website", "https://example.com/",
      "contact:instagram", "https://www.instagram.com/example/",
      "fee", "yes",
      "reservation", "required",
      "payment:cash", "no",
      "check_date", "2026-10-08"
    );
    var withKind = new HashMap<>(tags);
    withKind.putAll(Map.of("amenity", "restaurant", "name", "Wayward"));
    assertFeatures(14, List.of(tags), process(pointFeature(withKind)));
    // Other payment methods aren't carried: only cash, for "Cards only".
    assertFeatures(14, List.of(Map.of("payment:cards", "<null>")),
      process(pointFeature(Map.of("amenity", "restaurant", "name", "Wayward", "payment:cards", "yes"))));
  }

  @Test
  void websiteFieldsKeepTheirSources() {
    var tags = Map.<String, Object>of(
      "opening_hours", "24/7", "source:opening_hours", "https://example.org/hours",
      "opening_hours:notes", "Kitchen closes at 10pm", "source:opening_hours:notes", "https://example.org/menu",
      "payment:visa", "yes", "source:payment:visa", "https://example.org/faq",
      "website:menu", "https://example.org/menu", "source:website:menu", "https://example.org/");
    assertFeatures(14, List.of(tags), process(cafeWithOsmId(tags)));
  }

  @Test
  void testKeepsKindKeys() {
    assertFeatures(14, List.of(Map.of("leisure", "stadium")),
      process(pointFeature(Map.of("leisure", "stadium", "name", "Fenway Park"))));
    assertFeatures(14, List.of(Map.of("historic", "monument", "highway", "<null>")),
      process(pointFeature(Map.of("historic", "monument", "name", "Elm Monument"))));
    assertFeatures(14, List.of(Map.of("highway", "bus_stop")),
      process(pointFeature(Map.of("highway", "bus_stop", "name", "Elm St & 3rd Ave"))));
  }

  @Test
  void testImportance() {
    assertFeatures(14, List.of(Map.of("cardinal:importance", 0.25f)),
      process(pointFeature(Map.of("amenity", "cafe", "name", "Ritual", "cardinal:importance", "0.25"))));
    for (var tags : List.<Map<String, Object>>of(Map.of(), Map.of("cardinal:importance", "high"),
      Map.of("cardinal:importance", "NaN"))) {
      var withTags = new HashMap<>(tags);
      withTags.putAll(Map.of("amenity", "cafe", "name", "Ritual"));
      assertFeatures(14, List.of(Map.of("cardinal:importance", "<null>")), process(pointFeature(withTags)));
    }
    // on backcountry POIs too
    assertFeatures(14, List.of(Map.of("cardinal:importance", 0.5f)),
      process(pointFeature(Map.of("natural", "spring", "name", "Spring", "cardinal:importance", "0.5"))));
  }

  @Test
  void testNamesForGeocoderOnlyAtZ14() {
    var features = process(pointFeature(Map.of(
      "railway", "station",
      "name", "Central",
      "name:fr", "Centrale",
      "alt_name", "Central Station",
      "short_name:en", "CS",
      "loc_name", "The Hub",
      "int_name", "Central International"
    )));
    assertFeatures(14, List.of(Map.of(
      "name", "Central",
      "name:fr", "Centrale",
      "alt_name", "Central Station",
      "short_name:en", "CS",
      "loc_name", "The Hub",
      "int_name", "Central International",
      "name_int", "Central International"
    )), features);
    assertFeatures(12, List.of(Map.of(
      "name", "Central",
      "name:fr", "<null>",
      "alt_name", "<null>",
      "short_name:en", "<null>",
      "loc_name", "<null>",
      "int_name", "<null>",
      "name_int", "Central International"
    )), features);
  }

  @Test
  void testAssociatedStreetOnNodePoi() {
    profile.preprocessOsmRelation(new OsmElement.Relation(9,
      new HashMap<>(Map.of("type", "associatedStreet", "name", "Rue de la Paix")),
      List.of(new OsmElement.Relation.Member(OsmElement.Type.NODE, 123, "house"))));
    assertFeatures(14, List.of(Map.of("addr:street", "Rue de la Paix")), process(cafeWithOsmId(Map.of())));
    assertFeatures(14, List.of(Map.of("addr:street", "Valencia St")),
      process(cafeWithOsmId(Map.of("addr:street", "Valencia St"))));
  }

  @Test
  void testFenwayPark() {
    assertFeatures(7, List.of(Map.of(
      "_layer", "poi",
      "class", "stadium",
      "subclass", "stadium",
      "name", "Fenway Park",
      "rank", "<null>",
      "_minzoom", 14,
      "_labelgrid_size", 64d
    )), process(pointFeature(Map.of(
      "leisure", "stadium",
      "name", "Fenway Park"
    ))));
  }

  @ParameterizedTest
  @ValueSource(booleans = {false, true})
  void testFunicularHalt(boolean area) {
    assertFeatures(7, List.of(Map.of(
      "_layer", "poi",
      "class", "railway",
      "subclass", "halt",
      "rank", "<null>",
      "_minzoom", 12
    )), process(feature(area, Map.of(
      "railway", "station",
      "funicular", "yes",
      "name", "station"
    ))));
  }

  @ParameterizedTest
  @ValueSource(booleans = {false, true})
  void testSubway(boolean area) {
    assertFeatures(7, List.of(Map.of(
      "_layer", "poi",
      "class", "railway",
      "subclass", "subway",
      "rank", "<null>",
      "_minzoom", 12
    )), process(feature(area, Map.of(
      "railway", "station",
      "station", "subway",
      "name", "station"
    ))));
  }

  private List<FeatureCollector.Feature> testAggStops(List<SourceFeature> sourceFeatures) {
    sourceFeatures.forEach(this::process);

    List<FeatureCollector.Feature> features = new ArrayList<>();
    profile.finish(OpenMapTilesProfile.OSM_SOURCE, featureCollectorFactory, features::add);

    return features;
  }

  @Test
  void testAggStopJustOne() {
    var result = testAggStops(List.of(pointFeature(Map.of(
      "highway", "bus_stop",
      "name", "station",
      "uic_ref", "1"
    ))));
    assertFeatures(14, List.of(Map.of(
      "_layer", "poi",
      "class", "bus",
      "subclass", "bus_stop",
      "agg_stop", 1,
      "_minzoom", 14
    )), result);
  }

  @Test
  void testAggStopTwoWithSameSubclass() {
    var result = testAggStops(List.of(
      pointFeature(Map.of(
        "railway", "tram_stop",
        "name", "station",
        "name:es", "test 1",
        "uic_ref", "1"
      )),
      pointFeature(Map.of(
        "railway", "tram_stop",
        "name", "station",
        "name:es", "test 2",
        "uic_ref", "1"
      ))
    ));
    assertFeatures(14, List.of(
      Map.of(
        "_layer", "poi",
        "name:es", "test 1",
        "class", "railway",
        "subclass", "tram_stop",
        "agg_stop", 1,
        "_minzoom", 14
      ),
      Map.of(
        "_layer", "poi",
        "name:es", "test 2",
        "class", "railway",
        "subclass", "tram_stop",
        "agg_stop", "<null>",
        "_minzoom", 14
      )
    ), result);
  }

  @Test
  void testAggStopThreeWithMixedSubclass() {
    var result = testAggStops(List.of(
      pointFeature(Map.of(
        "highway", "bus_stop",
        "name", "station",
        "name:es", "test 1",
        "uic_ref", "1"
      )),
      pointFeature(Map.of(
        "highway", "bus_stop",
        "name", "station",
        "name:es", "test 2",
        "uic_ref", "1"
      )),
      pointFeature(Map.of(
        "railway", "tram_stop",
        "name", "station",
        "name:es", "test 3",
        "uic_ref", "1"
      ))
    ));
    assertFeatures(14, List.of(
      Map.of(
        "_layer", "poi",
        "name:es", "test 1",
        "class", "bus",
        "subclass", "bus_stop",
        "agg_stop", "<null>",
        "_minzoom", 14
      ),
      Map.of(
        "_layer", "poi",
        "name:es", "test 2",
        "class", "bus",
        "subclass", "bus_stop",
        "agg_stop", "<null>",
        "_minzoom", 14
      ),
      Map.of(
        "_layer", "poi",
        "name:es", "test 3",
        "class", "railway",
        "subclass", "tram_stop",
        "agg_stop", 1,
        "_minzoom", 14
      )
    ), result);
  }

  @Test
  void testAggStopThreeWithSameSubclass() {
    var result = testAggStops(List.of(
      SimpleFeature.create(newPoint(0, 0), Map.of(
        "highway", "bus_stop",
        "name", "station",
        "name:es", "test 1",
        "uic_ref", "1"
      ), OpenMapTilesProfile.OSM_SOURCE, null, 0),
      SimpleFeature.create(newPoint(1, 0), Map.of(
        "highway", "bus_stop",
        "name", "station",
        "name:es", "test 2",
        "uic_ref", "1"
      ), OpenMapTilesProfile.OSM_SOURCE, null, 1),
      SimpleFeature.create(newPoint(2, 0), Map.of(
        "highway", "bus_stop",
        "name", "station",
        "name:es", "test 3",
        "uic_ref", "1"
      ), OpenMapTilesProfile.OSM_SOURCE, null, 2)
    ));
    assertFeatures(14, List.of(
      Map.of(
        "_layer", "poi",
        "name:es", "test 1",
        "class", "bus",
        "subclass", "bus_stop",
        "agg_stop", "<null>",
        "_minzoom", 14
      ),
      Map.of(
        "_layer", "poi",
        "name:es", "test 2",
        "class", "bus",
        "subclass", "bus_stop",
        "agg_stop", 1,
        "_minzoom", 14
      ),
      Map.of(
        "_layer", "poi",
        "name:es", "test 3",
        "class", "bus",
        "subclass", "bus_stop",
        "agg_stop", "<null>",
        "_minzoom", 14
      )
    ), result);
  }

  @ParameterizedTest
  @ValueSource(booleans = {false, true})
  void testPlaceOfWorshipFromReligionTag(boolean area) {
    assertFeatures(7, List.of(Map.of(
      "_layer", "poi",
      "class", "place_of_worship",
      "subclass", "religion value",
      "rank", "<null>",
      "_minzoom", 14
    )), process(feature(area, Map.of(
      "amenity", "place_of_worship",
      "religion", "religion value",
      "name", "station"
    ))));
  }

  @Test
  void testPitchFromSportTag() {
    assertFeatures(7, List.of(Map.of(
      "_layer", "poi",
      "class", "pitch",
      "subclass", "soccer",
      "rank", "<null>"
    )), process(pointFeature(Map.of(
      "leisure", "pitch",
      "sport", "soccer",
      "name", "station"
    ))));
  }

  @ParameterizedTest
  @ValueSource(booleans = {false, true})
  void testInformation(boolean area) {
    assertFeatures(7, List.of(Map.of(
      "_layer", "poi",
      "class", "information",
      "subclass", "infotype",
      "layer", 3L,
      "level", 2L,
      "indoor", 1,
      "rank", "<null>"
    )), process(feature(area, Map.of(
      "tourism", "information",
      "information", "infotype",
      "name", "station",
      "layer", "3",
      "level", "2",
      "indoor", "yes"
    ))));
  }

  @ParameterizedTest
  @ValueSource(booleans = {false, true})
  void testFerryTerminal(boolean area) {
    assertFeatures(7, List.of(Map.of(
      "_layer", "poi",
      "class", "ferry_terminal",
      "subclass", "ferry_terminal",
      "name", "Water Taxi",
      "_minzoom", 12
    )), process(feature(area, Map.of(
      "amenity", "ferry_terminal",
      "information", "infotype",
      "name", "Water Taxi",
      "layer", "3",
      "level", "2",
      "indoor", "yes"
    ))));
  }

  @Test
  void testGridRank() throws GeometryException {
    var layerName = Poi.LAYER_NAME;
    Assertions.assertEquals(List.of(), profile.postProcessLayerFeatures(layerName, 13, List.of()));

    Assertions.assertEquals(List.of(pointFeature(
      layerName,
      Map.of("rank", 1),
      1
    )), profile.postProcessLayerFeatures(layerName, 14, List.of(pointFeature(
      layerName,
      Map.of(),
      1
    ))));

    Assertions.assertEquals(List.of(
      pointFeature(
        layerName,
        Map.of("rank", 1, "name", "a"),
        1
      ), pointFeature(
        layerName,
        Map.of("rank", 2, "name", "b"),
        1
      ), pointFeature(
        layerName,
        Map.of("rank", 1, "name", "c"),
        2
      )
    ), profile.postProcessLayerFeatures(layerName, 14, List.of(
      pointFeature(
        layerName,
        Map.of("name", "a"),
        1
      ),
      pointFeature(
        layerName,
        Map.of("name", "b"),
        1
      ),
      pointFeature(
        layerName,
        Map.of("name", "c"),
        2
      )
    )));
  }

  @Test
  void testEmbassy() {
    assertFeatures(7, List.of(Map.of(
      "_layer", "poi",
      "class", "office",
      "subclass", "diplomatic",
      "name", "The Embassy"
    )), process(pointFeature(Map.of(
      "office", "diplomatic",
      "name", "The Embassy"
    ))));
  }

  @Test
  void testLocksmith() {
    assertFeatures(7, List.of(Map.of(
      "_layer", "poi",
      "class", "shop",
      "subclass", "locksmith",
      "name", "The Locksmith"
    )), process(pointFeature(Map.of(
      "shop", "locksmith",
      "name", "The Locksmith"
    ))));
  }

  @Test
  void testAtm() {
    List<Map<String, Object>> expected = List.of(Map.of(
      "_layer", "poi",
      "class", "atm",
      "subclass", "atm",
      "name", "ATM name"
    ));
    // prefer name, otherwise fall back to operator, or else network
    assertFeatures(14, expected, process(pointFeature(Map.of(
      "amenity", "atm",
      "name", "ATM name"
    ))));
    assertFeatures(14, expected, process(pointFeature(Map.of(
      "amenity", "atm",
      "name", "ATM name",
      "operator", "ATM operator",
      "network", "ATM network"
    ))));
    assertFeatures(14, expected, process(pointFeature(Map.of(
      "amenity", "atm",
      "operator", "ATM name",
      "network", "ATM network"
    ))));
    assertFeatures(14, expected, process(pointFeature(Map.of(
      "amenity", "atm",
      "network", "ATM name"
    ))));
  }

  @Test
  void testParcelLocker() {
    List<Map<String, Object>> expected = List.of(Map.of(
      "_layer", "poi",
      "class", "post",
      "subclass", "parcel_locker",
      "name", "Parcel Locker name"
    ));
    assertFeatures(14, expected, process(pointFeature(Map.of(
      "amenity", "parcel_locker",
      "brand", "Parcel Locker name"
    ))));
    assertFeatures(14, expected, process(pointFeature(Map.of(
      "amenity", "parcel_locker",
      "operator", "Parcel Locker name"
    ))));
    assertFeatures(14, expected, process(pointFeature(Map.of(
      "amenity", "parcel_locker",
      "operator", "Parcel Locker",
      "ref", "name"
    ))));
  }

  @Test
  void testParcelLockerCornerCase() {
    List<Map<String, Object>> expected = List.of(Map.of(
      "_layer", "poi",
      "class", "post",
      "subclass", "parcel_locker",
      "name", "Corner Case"
    ));
    // no brand, no operator, just ref
    assertFeatures(14, expected, process(pointFeature(Map.of(
      "amenity", "parcel_locker",
      "ref", "Corner Case"
    ))));
  }

  @Test
  void testChargingStation() {
    List<Map<String, Object>> expected = List.of(Map.of(
      "_layer", "poi",
      "class", "fuel",
      "subclass", "charging_station",
      "name", "Some Charging Station Operator"
    ));
    assertFeatures(14, expected, process(pointFeature(Map.of(
      "amenity", "charging_station",
      "brand", "Some Charging Station Operator"
    ))));
    assertFeatures(14, expected, process(pointFeature(Map.of(
      "amenity", "charging_station",
      "operator", "Some Charging Station Operator"
    ))));
    assertFeatures(14, expected, process(pointFeature(Map.of(
      "amenity", "charging_station",
      "operator", "Some Charging Station",
      "ref", "Operator"
    ))));
  }

}
