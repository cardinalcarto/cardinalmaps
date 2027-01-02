import 'dart:io';

import 'package:cardinal/offline/downloads/database.dart';
import 'package:cardinal/store/src/database.dart';
import 'package:drift/native.dart';
import 'package:drift_dev/api/migrations_native.dart';
import 'package:flutter_test/flutter_test.dart';

import 'migrations/cardinal/generated/schema.dart';

void main() {
  test('creation resumes after the first saved-place index', () async {
    final schema = await SchemaVerifier(GeneratedHelper())
        .schemaAt(GeneratedHelper.versions.last);
    addTearDown(schema.close);
    schema.rawDatabase
      ..execute("INSERT INTO saved_lists (name, position) VALUES ('Food', 0)")
      ..execute('DROP INDEX saved_places_once_at_top')
      ..execute('DROP TRIGGER saved_lists_no_cycle_on_update')
      ..execute('DROP TRIGGER saved_lists_no_cycle_on_insert')
      ..userVersion = 0;

    final db = CardinalDatabase(schema.newConnection());
    addTearDown(db.close);
    expect((await db.select(db.savedLists).getSingle()).name, 'Food');
    expect(schema.rawDatabase.userVersion, db.schemaVersion);
    await db.validateDatabaseSchema();
  });

  test(
    'an interrupted first open of the offline database can resume',
    () async {
      final dir = await Directory.systemTemp.createTemp();
      addTearDown(() => dir.delete(recursive: true));
      final file = File('${dir.path}/offline.sqlite');
      final first = OfflineDatabase(NativeDatabase.createInBackground(file));
      await first.customStatement('DROP INDEX chunk_files_file');
      await first.customStatement('PRAGMA user_version = 0');
      await first.close();

      final reopened = OfflineDatabase(NativeDatabase.createInBackground(file));
      addTearDown(reopened.close);
      await reopened.validateDatabaseSchema();
      final version = await reopened
          .customSelect('PRAGMA user_version')
          .getSingle();
      expect(version.read<int>('user_version'), reopened.schemaVersion);
    },
  );

  test('failed schema creation rolls back the preceding statements', () async {
    late List<String> Function() tables;
    final db = CardinalDatabase(
      NativeDatabase.memory(
        setup: (raw) {
          // Force a failure late in creation, when the second index is installed.
          raw.execute('CREATE TABLE saved_places_once_at_top (value INT)');
          tables = () => [
            for (final row in raw.select(
              "SELECT name FROM sqlite_master WHERE type = 'table'",
            ))
              row['name'] as String,
          ];
        },
      ),
    );
    addTearDown(db.close);
    await expectLater(
      db.select(db.places).get(),
      throwsA(isA<SqliteException>()),
    );
    expect(tables(), ['saved_places_once_at_top']);
  });

  test(
    'a failed upgrade leaves the old version and columns together',
    () async {
      final schema = await SchemaVerifier(GeneratedHelper()).schemaAt(8);
      addTearDown(schema.close);
      // Fail the second column addition after the first has succeeded.
      schema.rawDatabase.execute(
        'ALTER TABLE places ADD COLUMN osm_id INTEGER',
      );
      final db = CardinalDatabase(schema.newConnection());
      addTearDown(db.close);
      await expectLater(
        db.select(db.places).get(),
        throwsA(isA<SqliteException>()),
      );
      expect(schema.rawDatabase.userVersion, 8);
      final columns = schema.rawDatabase.select('PRAGMA table_info(places)');
      expect(columns.map((row) => row['name']), isNot(contains('osm_type')));
    },
  );
}
