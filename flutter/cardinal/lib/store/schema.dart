import 'package:drift/drift.dart';

/// An engine can go away even during the first open. Keep the schema and its
/// version in the same transaction so the next launch can start over cleanly.
Future<void> createSchema(Migrator m) {
  final db = m.database;
  return db.transaction(() async {
    // An older build may have stopped partway through creation, with version
    // still zero. Drift's CREATE TABLE already tolerates existing tables.
    // Rebuild the generated indexes and triggers without touching table data.
    for (final entity in db.allSchemaEntities) {
      if (entity is Index || entity is Trigger) await m.drop(entity);
    }
    await m.createAll();
    // Drift normally records this only after onCreate returns.
    await db.customStatement('PRAGMA user_version = ${db.schemaVersion}');
  });
}
