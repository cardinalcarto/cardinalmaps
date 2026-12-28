import 'dart:math';

/// A single profile for this installation. The avatar travels as a leading
/// emoji in the existing MLS-protected member name. Older apps display both,
/// and a name without a known prefix is always preserved as plain text.
class MapProfile {
  const MapProfile(this.name, this.emoji);

  final String name;
  final String emoji;

  String get encoded => emoji.isEmpty ? name : '$emoji $name';

  factory MapProfile.decode(String value) {
    final space = value.indexOf(' ');
    if (space > 0 && space < value.length - 1) {
      final emoji = value.substring(0, space);
      if (avatars.containsKey(emoji)) {
        return MapProfile(value.substring(space + 1), emoji);
      }
    }
    return MapProfile(value, '');
  }

  factory MapProfile.generate([Random? random]) {
    final source = random ?? Random.secure();
    final adjective = adjectives[source.nextInt(adjectives.length)];
    final avatar = avatars.entries.elementAt(source.nextInt(avatars.length));
    return MapProfile('$adjective ${avatar.value}', avatar.key);
  }
}

// The adjective and noun are chosen independently. Stick to friendly words
// that read well together and emoji that also work as small avatars.
// dart format off
const adjectives = [
  'Adventurous', 'Agile', 'Airy', 'Amber', 'Amethyst', 'Artistic',
  'Autumnal', 'Azure', 'Balanced', 'Blissful', 'Bold', 'Brave',
  'Breezy', 'Bright', 'Brilliant', 'Bubbly', 'Calm', 'Careful',
  'Caring', 'Celestial', 'Cheerful', 'Clever', 'Cloudy', 'Colorful',
  'Coral', 'Cosmic', 'Cozy', 'Creative', 'Curious', 'Dapper',
  'Daring', 'Dazzling', 'Delightful', 'Dewy', 'Diligent', 'Dreamy',
  'Eager', 'Earnest', 'Easygoing', 'Elegant', 'Emerald', 'Energetic',
  'Fair', 'Fancy', 'Fearless', 'Festive', 'Fluffy', 'Flying',
  'Friendly', 'Frosty', 'Gentle', 'Gleaming', 'Glowing', 'Golden',
  'Graceful', 'Grateful', 'Happy', 'Harmonious', 'Helpful', 'Hopeful',
  'Indigo', 'Jolly', 'Joyful', 'Kind', 'Lavender', 'Lively',
  'Lucky', 'Luminous', 'Lunar', 'Magical', 'Magnificent', 'Majestic',
  'Mellow', 'Merry', 'Mighty', 'Minty', 'Misty', 'Musical',
  'Nimble', 'Noble', 'Observant', 'Oceanic', 'Optimistic', 'Patient',
  'Peaceful', 'Pastel', 'Playful', 'Polite', 'Prancing', 'Proud',
  'Quick', 'Quiet', 'Radiant', 'Rainy', 'Resourceful', 'Rosy',
  'Royal', 'Ruby', 'Sapphire', 'Serene', 'Shining', 'Silver',
  'Singing', 'Skyward', 'Smiling', 'Snowy', 'Soaring', 'Sparkling',
  'Speedy', 'Spirited', 'Springy', 'Starry', 'Steady', 'Stellar',
  'Sunny', 'Swift', 'Teal', 'Thoughtful', 'Tranquil', 'Upbeat',
  'Vibrant', 'Violet', 'Wandering', 'Whimsical', 'Wise', 'Witty',
];

const avatars = {
  '🐶': 'Puppy', '🐱': 'Cat', '🐭': 'Mouse', '🐹': 'Hamster',
  '🐰': 'Rabbit', '🦊': 'Fox', '🐻': 'Bear', '🐼': 'Panda',
  '🐨': 'Koala', '🐯': 'Tiger', '🦁': 'Lion', '🐮': 'Calf',
  '🐸': 'Frog', '🌈': 'Rainbow', '🐣': 'Hatchling', '🐥': 'Chick',
  '🐧': 'Penguin', '🐦': 'Bird', '🐤': 'Chickadee', '🦆': 'Duck',
  '🦅': 'Eagle', '🦉': 'Owl', '🦇': 'Bat', '🐺': 'Wolf',
  '🐴': 'Horse', '🦄': 'Unicorn', '🐝': 'Bee', '🐛': 'Caterpillar',
  '🦋': 'Butterfly', '🐌': 'Snail', '🐞': 'Ladybug', '🐜': 'Ant',
  '🦗': 'Cricket', '🐢': 'Turtle', '🦎': 'Lizard', '🦖': 'Dinosaur',
  '🐙': 'Octopus', '🦑': 'Squid', '🦐': 'Shrimp', '🦞': 'Lobster',
  '🦀': 'Crab', '🐡': 'Pufferfish', '🐠': 'Angelfish', '🐟': 'Fish',
  '🐬': 'Dolphin', '🐳': 'Whale', '🦈': 'Shark', '🐊': 'Crocodile',
  '🐆': 'Leopard', '🦓': 'Zebra', '🌙': 'Moon', '🐘': 'Elephant',
  '🦏': 'Rhino', '🦛': 'Hippo', '🐪': 'Camel', '🦒': 'Giraffe',
  '🦘': 'Kangaroo', '🐃': 'Buffalo', '🐂': 'Ox', '🐏': 'Ram',
  '🐑': 'Sheep', '🦙': 'Llama', '🐐': 'Goat', '🦌': 'Deer',
  '🐩': 'Poodle', '🍃': 'Breeze', '🦚': 'Peacock', '🦜': 'Parrot',
  '🦢': 'Swan', '🦩': 'Flamingo', '🕊️': 'Dove', '🦝': 'Raccoon',
  '🦡': 'Badger', '🦦': 'Otter', '🦥': 'Sloth', '🐿️': 'Chipmunk',
  '🦔': 'Hedgehog', '🐉': 'Dragon', '🦕': 'Sauropod', '🐕': 'Dog',
  '🍏': 'Apple', '🍐': 'Pear', '🍊': 'Tangerine', '🍋': 'Lemon',
  '🍉': 'Watermelon', '🍇': 'Grapes', '🍓': 'Strawberry', '🍈': 'Melon',
  '🍒': 'Cherries', '🥭': 'Mango', '🍍': 'Pineapple', '🥥': 'Coconut',
  '🥝': 'Kiwi', '🍅': 'Tomato', '🥑': 'Avocado', '🥦': 'Broccoli',
  '🥬': 'Lettuce', '🥕': 'Carrot', '🌽': 'Corn', '🥔': 'Potato',
  '🍄': 'Mushroom', '🌰': 'Chestnut', '🌱': 'Sprout', '🌲': 'Pine',
  '🌳': 'Tree', '🌴': 'Palm', '🌵': 'Cactus', '🌿': 'Herb',
  '☘️': 'Shamrock', '🍀': 'Clover', '🍁': 'Maple', '🍂': 'Leaf',
  '🌷': 'Tulip', '🌹': 'Rose', '🌺': 'Hibiscus', '🌸': 'Blossom',
  '🌻': 'Sunflower', '🌼': 'Daisy', '🌾': 'Wheat', '🐚': 'Seashell',
};
// dart format on
