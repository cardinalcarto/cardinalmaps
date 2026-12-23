# Explore classifier errors

Every query where either expanded model missed the expected class on its first guess. Each column lists three predictions in order. Bold indicates the expected label. See [training and evaluation](README.md).

## Test

| Query | Expected | Frozen encoder | One epoch |
|---|---|---|---|
| where do they do a tasting menu with wine pairings | fine_dining | winery, wine_shop, brewery | winery, wine_shop, brewery |
| tagliatelle with meat sauce | pasta | moroccan, **pasta**, beef | moroccan, **pasta**, beef |
| buffalo style drumettes | wings | musical_instrument_store, music_venue, music_school | musical_instrument_store, music_venue, music_school |
| a frankfurter in a bun | hot_dogs | burgers, german, austrian | burgers, german, **hot_dogs** |
| a spot for thin French pancakes folded around strawberries | crepes | pancakes, french, fries | pancakes, french, fries |
| where's a good spot for a glazed cruller | donuts | crepes, **donuts**, bakery | crepes, **donuts**, bakery |
| lox and schmear on an everything | bagels | tex_mex, **bagels**, allergist | **bagels**, tex_mex, allergist |
| marinated ahi chunks on rice island style | poke | rice, asian, indonesian | rice, indonesian, marina |
| pierogi and bigos | polish | greek, **polish**, italian | **polish**, greek, italian |
| nasi lemak and roti canai | malaysian | indonesian, indian, bahai | indian, indonesian, bahai |
| where can I get rolls of film developed | photo_shop | movie_theater, **photo_shop**, copy_shop | movie_theater, **photo_shop**, copy_shop |
| where can I buy feed for my hens and salt blocks for the stock | farm_supply_store | fishing_store, **farm_supply_store**, pet_store | fishing_store, **farm_supply_store**, chicken |
| a specialist for wheels of brie and aged gouda | cheese_shop | geriatrics, orthopedics, hot_dogs | geriatrics, orthopedics, hot_dogs |
| paddle sport in a glass walled doubles court | padel | tennis, sports_field & tennis, canoeing | tennis, sports_field & tennis, canoeing |
| somewhere to pitch iron shoes at a stake for ringers | horseshoes | shoe_repair, shoe_store, **horseshoes** | shoe_repair, shoe_store, **horseshoes** |
| steps down to the underground railway | subway_entrance | subway_station, train_station, **subway_entrance** | subway_station, train_station, **subway_entrance** |
| a place where I can catch a boat across the harbour | ferry_terminal | marina, boat_rental, sailing | marina, boat_rental, sailing |
| a loo I can use in a wheelchair | accessible_restroom | wheelchair_ramp, limited_wheelchair_access, wheelchair_accessible | wheelchair_ramp, limited_wheelchair_access, wheelchair_accessible |

## Development

| Query | Expected | Frozen encoder | One epoch |
|---|---|---|---|
| I need sinkers and a new reel | fishing_store | fishing, **fishing_store**, movie_theater | fishing, **fishing_store**, movie_theater |
| track to race go carts | karting | track, **karting**, horse_racing | track, **karting**, horse_racing |
| where's the nearest multiplex | movie_theater | tex_mex, four_square, multifaith | tex_mex, four_square, multifaith |
| where can I hit the books and check out a novel | library | bookstore, **library**, little_free_library | bookstore, **library**, little_free_library |
| shops selling graphic novels | bookstore | fine_art_store, **bookstore**, board_game_store | **bookstore**, fine_art_store, board_game_store |
| a place that serves a full English fry up | breakfast | british, fries, buffet | british, fries, buffet |
| froyo | ice_cream | filipino, shinto, pho | filipino, shinto, pho |
| jerk chicken and festival bread | jamaican | chicken, **jamaican**, bakery | chicken, **jamaican**, bakery |
| a place for banh xeo and fresh spring rolls | vietnamese | self_storage, fish_market, sushi | sushi, **vietnamese**, fish_market |
| off licence | liquor_store | motocross, dairy_free_only, driving_school | motocross, dairy_free_only, driving_school |
| where to shop for a washer and dryer | appliance_store | laundry, **appliance_store**, car_wash | laundry, **appliance_store**, car_wash |
| overnight sites for travel trailers | rv_park | campground, **rv_park**, outdoor_gear_store | campground, **rv_park**, outdoor_gear_store |
| where can I get a cortado | coffee | spanish, mexican, salad | spanish, mexican, salad |
| bag of rice, lentils and a can of tomatoes | grocery_store | **grocery_store**, rice, food_bank | rice, **grocery_store**, food_bank |
| a shop for steaks to throw on the grill | butcher_shop | barbecue_grill, steakhouse, grill | steakhouse, barbecue_grill, grill |
| somewhere to get a po boy | sandwiches | animal_shelter, pediatrics, toy_store | pediatrics, restroom, animal_shelter |
| shop selling donated goods | thrift_store | food_bank, **thrift_store**, blood_donation | food_bank, **thrift_store**, blood_donation |
| local places to get my trousers pressed at a cleaners | dry_cleaning | **dry_cleaning**, tailor, clothing_store | tailor, **dry_cleaning**, clothing_store |
