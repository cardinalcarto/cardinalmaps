Pod::Spec.new do |s|
  s.name = 'shared_maps'
  s.version = '0.0.1'
  s.summary = 'On-device collaborative maps for Cardinal.'
  s.homepage = 'https://cardinal.place'
  s.license = { :file => '../LICENSE' }
  s.author = 'Cardinal Cartography'
  s.module_name = 'shared_maps_flutter'
  s.source = { :path => '.' }
  s.source_files = 'Classes/**/*'
  s.platform = :ios, '16.0'
  s.dependency 'Flutter'
  s.resources = 'PrivacyInfo.xcprivacy'
  s.script_phase = {
    :name => 'Build Rust library',
    :script => 'sh "$PODS_TARGET_SRCROOT/../cargokit/build_pod.sh" ../../../crates/shared_maps_flutter shared_maps_flutter',
    :execution_position => :before_compile,
    :input_files => ['${BUILT_PRODUCTS_DIR}/cargokit_phony'],
    :output_files => ["${PODS_CONFIGURATION_BUILD_DIR}/shared_maps_flutter/libshared_maps_flutter.a"],
  }
  s.pod_target_xcconfig = {
    'DEFINES_MODULE' => 'YES',
    'EXCLUDED_ARCHS[sdk=iphonesimulator*]' => 'i386',
    'OTHER_LDFLAGS' => '-force_load ${PODS_CONFIGURATION_BUILD_DIR}/shared_maps_flutter/libshared_maps_flutter.a -Wl,-unexported_symbol,__R* -Wl,-unexported_symbol,__ZN*',
    'DEAD_CODE_STRIPPING' => 'YES',
  }
end
