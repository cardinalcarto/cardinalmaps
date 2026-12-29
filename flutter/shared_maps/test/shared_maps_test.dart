import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:shared_maps/shared_maps.dart';

void main() {
  test('offline edits and pending requests survive reopening', () async {
    final dir = await Directory.systemTemp.createTemp('maps-');
    addTearDown(() => dir.delete(recursive: true));
    await initSharedMaps();
    final seed = List.generate(64, (i) => i);
    final first = await NativeMaps.open(path: dir.path, seed: seed);
    final map = await first.act(
      map: '',
      localOnly: true,
      action: jsonEncode({
        'action': 'create',
        'title': 'Long weekend',
        'name': 'Unverified name',
      }),
    );
    await first.act(
      map: map,
      localOnly: true,
      action: jsonEncode({
        'action': 'add',
        'place': {
          'id': '1',
          'name': 'Museum',
          'note': 'Check opening hours',
          'emoji': '',
          'lat': 3.5,
          'lon': 30,
        },
      }),
    );
    final id = await first.installation();
    first.dispose();

    final next = await NativeMaps.open(path: dir.path, seed: seed);
    addTearDown(next.dispose);
    expect(await next.installation(), id);
    final view = jsonDecode(await next.takeUpdates())[map];
    expect(view['id'], map);
    expect(view['title']['value'], 'Long weekend');
    expect(view['places'][0]['author'], id);
    expect(view['pending'], 1);
    expect(jsonDecode(await next.takeUpdates()), isEmpty);
    final req = await next.begin(map: map);
    expect(req!.path, '/v1/maps/create');
    expect(latin1.decode(req.bytes), isNot(contains('Long weekend')));
    final append = await next.receive(
      map: map,
      status: 200,
      bytes: utf8.encode('{"head":0}'),
    );
    expect(append!.path, '/v1/maps/append');
    expect(latin1.decode(append.bytes), isNot(contains('Museum')));
    expect(latin1.decode(append.bytes), isNot(contains('Check opening hours')));
    await expectLater(next.preview(fragment: 'not-a-link'), throwsA(anything));
  });
}
