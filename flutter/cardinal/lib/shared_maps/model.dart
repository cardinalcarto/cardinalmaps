/// Filtered, local display data. No MLS state, link secrets or Loro history.
library;

import 'profile.dart';

typedef Fields = Map<String, dynamic>;

enum MapRole {
  viewer('Viewer'),
  admin('Editor');

  const MapRole(this.label);
  final String label;

  bool get canEdit => this == admin;
  bool get canManage => this == admin;
}

enum MapStatus {
  creating,
  joining,
  active,
  leaving,
  deleting,
  declined,
  conflict,
  revoked,
  removed,
  left,
  cancelled,
  closed,
  expired,
  unavailable;

  bool get syncs => switch (this) {
    creating || joining || active || leaving || deleting => true,
    _ => false,
  };
}

/// Identify the most recent editor and the operation that produced a value.
class Attribution {
  const Attribution(this.author, this.op);
  final String author;
  final String op;
}

class SharedTitle extends Attribution {
  SharedTitle(Fields data)
    : text = data['value'] as String,
      super(data['author'], data['op']);
  final String text;
}

class SharedListTitle extends SharedTitle {
  SharedListTitle(super.data);
}

class SharedList {
  SharedList(Fields data)
    : id = data['id'],
      parent = data['parent'],
      visible = data['visible'],
      title = data['title'] == null ? null : SharedListTitle(data['title']);
  final String id;
  final String? parent;

  /// Null when only part of this list is on the map.
  final bool? visible;
  final SharedListTitle? title;

  // A blocked author's list name is redacted by the native client. Their
  // list still provides a home for other people's contributions.
  String get name => title?.text ?? 'Shared list';
}

class SharedPlace extends Attribution {
  factory SharedPlace.fromJson(Fields data) => SharedPlace._(
    data['value'] as Fields,
    data['list'],
    data['visible'] ?? false,
    data['author'],
    data['op'],
  );

  SharedPlace._(Fields value, this.list, this.visible, super.author, super.op)
    : id = value['id'],
      name = value['name'],
      note = value['note'],
      emoji = value['emoji'],
      lat = (value['lat'] as num).toDouble(),
      lon = (value['lon'] as num).toDouble();
  final String id;
  final String? list;
  final bool visible;
  final String name;
  final String note;
  final String emoji;
  final double lat;
  final double lon;
}

class MapMember extends Attribution {
  MapMember(Fields data)
    : role = MapRole.values.byName(data['role']),
      profile = MapProfile.decode(data['blocked'] ? '' : data['name']),
      blocked = data['blocked'],
      leaving = data['leaving'],
      super(data['id'], data['op']);
  final MapRole role;
  final MapProfile profile;
  String get name => profile.name;
  String get label => blocked
      ? 'Blocked member'
      : name.isEmpty
      ? 'Member'
      : name;
  final bool blocked;
  final bool leaving;
}

class MapAccessRequest extends Attribution {
  MapAccessRequest(Fields data)
    : profile = MapProfile.decode(data['name'] ?? ''),
      super(data['id'], data['request']);

  // Older requests have a code but no signed profile preview.
  final MapProfile profile;
}

class MapInvitation {
  MapInvitation(Fields data) : id = data['id'], pending = data['pending'];

  final String id;
  final bool pending;
}

List<T> _readList<T>(dynamic items, T Function(Fields) read) => [
  for (final item in items as List? ?? const []) read(item as Fields),
];

// Removed maps expose only this installation's unconfirmed values. They
// have no shared attribution, map marker, or shareable operation ID.
String _draftPlace(Fields value) => [
  '${value['emoji']} ${value['name']}'.trim(),
  if ((value['note'] as String).isNotEmpty) value['note'],
  '${value['lat']}, ${value['lon']}',
].join('\n');

class SharedMap {
  SharedMap(Fields data)
    : id = data['id'],
      status = MapStatus.values.byName(data['state']),
      title = data['title'] == null ? null : SharedTitle(data['title']),
      role = data['role'] == null ? null : MapRole.values.byName(data['role']),
      requestId = data['request'],
      joiningName = data['joiningName'],
      requestProfile = MapProfile.decode(data['requestName'] ?? ''),
      sent = data['sent'] ?? false,
      cancelling = data['cancel'] ?? false,
      canLeave = data['canLeave'] ?? false,
      canClose = data['canClose'] ?? false,
      unpublished = data['unpublished'] ?? false,
      pending = data['pending'] ?? 0,
      visible = data['visible'],
      discarded = data['discarded'] ?? false,
      needsDismissal = data['needsDismissal'] ?? false,
      draftTitle = data['draftTitle'],
      draftLists = List<String>.from(data['draftLists'] ?? const []),
      draftPlaces = _readList(data['draftPlaces'], _draftPlace),
      reports = data['reports'] ?? 0,
      failedReports = data['failedReports'] ?? 0,
      members = _readList(data['members'], MapMember.new),
      requests = _readList(data['requests'], MapAccessRequest.new),
      link = data['link'] == null ? null : MapInvitation(data['link']),
      lists = _readList(data['lists'], SharedList.new),
      places = _readList(data['places'], SharedPlace.fromJson);

  final String id;
  final MapStatus status;
  final SharedTitle? title;
  final MapRole? role;
  final String? requestId;
  final String? joiningName;
  final MapProfile requestProfile;
  final bool sent;
  final bool cancelling;
  final bool canLeave;
  final bool canClose;
  final bool unpublished;
  final int pending;

  /// Null when only part of this shared map is selected.
  final bool? visible;
  final bool discarded;
  final bool needsDismissal;
  final String? draftTitle;
  final List<String> draftLists;
  final List<String> draftPlaces;
  final int reports;
  final int failedReports;
  final List<MapMember> members;
  final List<MapAccessRequest> requests;
  final MapInvitation? link;
  final List<SharedList> lists;
  final List<SharedPlace> places;
  late final _byId = {for (final list in lists) list.id: list};

  bool get joined => status == MapStatus.active || status == MapStatus.creating;
  bool get syncs =>
      status.syncs || (status == MapStatus.removed && pending > 0);
  bool get openBeforeJoining => status.syncs || needsDismissal;
  bool get canEdit => joined && (role?.canEdit ?? false);
  bool get canManage => joined && (role?.canManage ?? false);
  MapMember? member(String id) =>
      members.where((m) => m.author == id).firstOrNull;
  SharedPlace? place(String id, {String? list}) =>
      places.where((p) => p.id == id && p.list == list).firstOrNull;
  SharedList? list(String? id) => _byId[id];
  List<SharedList> listsIn(String? parent) =>
      lists.where((item) => item.parent == parent).toList();
  List<SharedPlace> placesIn(String? parent) =>
      places.where((item) => item.list == parent).toList();

  List<SharedList> pathTo(String? id) {
    final path = <SharedList>[];
    for (var item = list(id); item != null; item = list(item.parent)) {
      path.add(item);
    }
    return path.reversed.toList();
  }

  String pathLabel(String? id) => [
    title?.text ?? 'Shared map',
    for (final item in pathTo(id)) item.name,
  ].join(' › ');
}
