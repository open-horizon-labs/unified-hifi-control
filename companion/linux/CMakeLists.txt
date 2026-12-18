cmake_minimum_required(VERSION 3.21)
project(hiphidj LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_AUTOMOC ON)
set(CMAKE_AUTORCC ON)
if(NOT CMAKE_BUILD_TYPE)
  set(CMAKE_BUILD_TYPE Release)
endif()

find_package(Qt6 REQUIRED COMPONENTS Core Gui Network Qml Quick QuickControls2 DBus Test)

# Link the very same archive Xcode embeds. Cargo tracks Rust, build scripts,
# generated assets and workspace dependencies; CMake owns only the native shell.
get_filename_component(UHC_ROOT "${CMAKE_CURRENT_SOURCE_DIR}/../.." ABSOLUTE)
find_program(CARGO cargo REQUIRED)
set(CARGO_TARGET_DIR "${UHC_ROOT}/target" CACHE PATH "Cargo output directory")
set(ENGINE_PROFILE debug)
set(ENGINE_OPTIONS "")
if(CMAKE_BUILD_TYPE STREQUAL "Release")
  set(ENGINE_PROFILE release)
  set(ENGINE_OPTIONS --release)
endif()
set(ENGINE_ARCHIVE "${CARGO_TARGET_DIR}/${ENGINE_PROFILE}/libuhc_phone.a")
add_custom_target(companion_engine
  COMMAND "${CARGO}" build --locked -p uhc-phone --target-dir "${CARGO_TARGET_DIR}" ${ENGINE_OPTIONS}
  WORKING_DIRECTORY "${UHC_ROOT}"
  BYPRODUCTS "${ENGINE_ARCHIVE}"
  VERBATIM)

# Everything but main.cpp, shared by the app and the tests, so each source
# compiles once and a new file in src/ needs no line here.
file(GLOB hiphidj_sources CONFIGURE_DEPENDS src/*.cpp src/*.h)
list(REMOVE_ITEM hiphidj_sources ${CMAKE_SOURCE_DIR}/src/main.cpp)
add_library(hiphidj_core STATIC ${hiphidj_sources})
target_include_directories(hiphidj_core PUBLIC src)
target_link_libraries(hiphidj_core PUBLIC
  Qt6::Core Qt6::Gui Qt6::Network Qt6::Qml Qt6::Quick Qt6::QuickControls2 Qt6::DBus)
target_compile_options(hiphidj_core PUBLIC -Wall -Wextra)

add_executable(hiphidj src/main.cpp src/resources.qrc)
find_package(PkgConfig REQUIRED)
pkg_check_modules(SOUP REQUIRED IMPORTED_TARGET libsoup-3.0)
add_dependencies(hiphidj_core companion_engine)
target_include_directories(hiphidj_core PRIVATE "${UHC_ROOT}/crates/phone/include")
target_link_libraries(hiphidj_core PRIVATE PkgConfig::SOUP "${ENGINE_ARCHIVE}" ${CMAKE_DL_LIBS})
target_link_libraries(hiphidj PRIVATE hiphidj_core)

# The tests load the real Main.qml, so they carry the resources too.
enable_testing()
add_executable(hiphidj_tests tests/hiphidj_tests.cpp src/resources.qrc)
target_link_libraries(hiphidj_tests PRIVATE hiphidj_core Qt6::Test)
add_test(NAME hiphidj_tests COMMAND hiphidj_tests)
add_executable(lyrics_tests tests/lyrics_tests.cpp)
target_link_libraries(lyrics_tests PRIVATE hiphidj_core Qt6::Test)
add_test(NAME lyrics_tests COMMAND lyrics_tests)
add_test(NAME proxy_policy COMMAND python3 ${CMAKE_CURRENT_SOURCE_DIR}/tests/proxy_policy.py $<TARGET_FILE:hiphidj>)
set_tests_properties(proxy_policy PROPERTIES TIMEOUT 15)
set_tests_properties(hiphidj_tests PROPERTIES ENVIRONMENT QT_QPA_PLATFORM=offscreen)
file(GLOB companion_tests CONFIGURE_DEPENDS tests/*_test.cpp)
foreach(source IN LISTS companion_tests)
  get_filename_component(test "${source}" NAME_WE)
  add_executable(${test} ${source} src/resources.qrc)
  target_link_libraries(${test} PRIVATE hiphidj_core Qt6::Test)
  add_test(NAME ${test} COMMAND ${test})
  set_tests_properties(${test} PROPERTIES ENVIRONMENT QT_QPA_PLATFORM=offscreen)
endforeach()

# `cmake --install build --prefix ~/.local` puts the app in the launcher
# before it is packaged; a package installs the same files under /usr.
include(GNUInstallDirs)
install(TARGETS hiphidj RUNTIME DESTINATION ${CMAKE_INSTALL_BINDIR})
install(PROGRAMS bin/hiphidj-remote DESTINATION ${CMAKE_INSTALL_BINDIR})
install(FILES src/DJ.md DESTINATION ${CMAKE_INSTALL_DATADIR}/hiphidj/skills/hiphi-dj RENAME SKILL.md)
install(FILES share/hiphidj.desktop DESTINATION ${CMAKE_INSTALL_DATADIR}/applications)
install(FILES ../apple_music_ios/Xcode/AppleMusicIOSCompanionHost/Assets.xcassets/AppIcon.appiconset/AppIcon1024.png
        DESTINATION ${CMAKE_INSTALL_DATADIR}/icons/hicolor/1024x1024/apps RENAME hiphidj.png)
install(FILES LICENSE DESTINATION ${CMAKE_INSTALL_DATADIR}/licenses/hiphidj RENAME LICENSE-Qt)
install(FILES "${UHC_ROOT}/LICENSE" DESTINATION ${CMAKE_INSTALL_DATADIR}/licenses/hiphidj)
