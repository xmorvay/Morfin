cmake_minimum_required(VERSION 3.24)
project(MorfinDesktop VERSION 0.8.2 LANGUAGES CXX RC)
include(FetchContent)
FetchContent_Declare(imgui
  URL https://codeload.github.com/ocornut/imgui/zip/6d910d5487d11ca567b61c7824b0c78c569d62f0
  URL_HASH SHA256=138804E5D53207E8CE7BA9F8BAF7BA31417B7B4B0549696D7EC913DAF38D16C1)
FetchContent_MakeAvailable(imgui)
set(ui "${imgui_SOURCE_DIR}")
file(DOWNLOAD https://raw.githubusercontent.com/nlohmann/json/v3.12.0/single_include/nlohmann/json.hpp
  "${CMAKE_CURRENT_BINARY_DIR}/json.hpp"
  EXPECTED_HASH SHA256=AAF127C04CB31C406E5B04A63F1AE89369FCCDE6D8FA7CDDA1ED4F32DFC5DE63 TLS_VERIFY ON)
# Rebuild the embedded shader when its standalone source changes.
set(shader "${CMAKE_CURRENT_SOURCE_DIR}/intro.hlsl")
set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS "${shader}")
file(READ "${shader}" shader_source)
# Older MSVC builds reject a single string literal this large (C2026); adjacent
# raw string literals concatenate without changing the shader text.
string(LENGTH "${shader_source}" shader_length)
set(shader_literals "")
set(shader_at 0)
while(shader_at LESS shader_length)
  string(SUBSTRING "${shader_source}" ${shader_at} 12000 shader_chunk)
  string(LENGTH "${shader_chunk}" shader_chunk_length)
  string(APPEND shader_literals "\n    R\"shader(${shader_chunk})shader\"")
  math(EXPR shader_at "${shader_at} + ${shader_chunk_length}")
endwhile()
file(WRITE "${CMAKE_CURRENT_BINARY_DIR}/intro_source.inc"
  "static constexpr char source[] =${shader_literals};\n")

add_executable(Morfin WIN32 main.cc desktop.cc audio.cc profiles.cc runtime.cc
  ${ui}/imgui.cpp ${ui}/imgui_draw.cpp ${ui}/imgui_tables.cpp ${ui}/imgui_widgets.cpp
  ${ui}/backends/imgui_impl_win32.cpp ${ui}/backends/imgui_impl_dx12.cpp)
target_include_directories(Morfin PRIVATE "${CMAKE_CURRENT_BINARY_DIR}" ${ui} ${ui}/backends)
target_compile_features(Morfin PRIVATE cxx_std_20)
target_compile_definitions(Morfin PRIVATE UNICODE _UNICODE NOMINMAX WIN32_LEAN_AND_MEAN)
target_compile_options(Morfin PRIVATE "$<$<COMPILE_LANGUAGE:CXX>:/utf-8>")
target_link_libraries(Morfin PRIVATE d3d12 dxgi d3dcompiler dwmapi ole32 shell32 uuid)
if(NOT MORFIN_ICON)
  set(MORFIN_ICON "${CMAKE_CURRENT_SOURCE_DIR}/f/Morfin.ico")
endif()
if(MORFIN_ICON)
  file(TO_CMAKE_PATH "${MORFIN_ICON}" icon)
  file(WRITE "${CMAKE_CURRENT_BINARY_DIR}/icon.rc" "101 ICON \"${icon}\"\n")
  file(APPEND "${CMAKE_CURRENT_BINARY_DIR}/icon.rc" "STRINGTABLE\nBEGIN\n  201 \"Morfin\"\nEND\n")
  target_sources(Morfin PRIVATE "${CMAKE_CURRENT_BINARY_DIR}/icon.rc")
endif()

if(DEFINED ENV{MORFIN_BUILD_ID})
  file(WRITE "${CMAKE_CURRENT_BINARY_DIR}/build-id.txt" "MORFIN-BUILD-ID:$ENV{MORFIN_BUILD_ID};")
  file(APPEND "${CMAKE_CURRENT_BINARY_DIR}/icon.rc" "103 RCDATA \"${CMAKE_CURRENT_BINARY_DIR}/build-id.txt\"\n")
endif()
set(defaults "$<TARGET_FILE_DIR:Morfin>/bin/defaults")
add_custom_command(TARGET Morfin POST_BUILD
  COMMAND ${CMAKE_COMMAND} -E make_directory "${defaults}"
  COMMAND ${CMAKE_COMMAND} -E copy_if_different
    "${CMAKE_CURRENT_SOURCE_DIR}/j/Morvay.json"
    "${CMAKE_CURRENT_SOURCE_DIR}/j/Morvay AMD.json"
    "${CMAKE_CURRENT_SOURCE_DIR}/j/Morvay Ultra.json"
    "${CMAKE_CURRENT_SOURCE_DIR}/j/launcher-config.json" "${defaults}"
  COMMAND ${CMAKE_COMMAND} -E copy_if_different "${CMAKE_CURRENT_SOURCE_DIR}/../../keyboard/bindings-trq.ini" "${defaults}/bindings.ini"
  COMMAND ${CMAKE_COMMAND} -E copy_if_different "${CMAKE_CURRENT_SOURCE_DIR}/../../keyboard/settings-example.ini" "${defaults}/settings.ini"
  COMMAND ${CMAKE_COMMAND} -E copy_directory "${CMAKE_CURRENT_SOURCE_DIR}/f" "$<TARGET_FILE_DIR:Morfin>/bin/skin"
  COMMAND ${CMAKE_COMMAND} -E copy_directory "${CMAKE_CURRENT_SOURCE_DIR}/../../music" "$<TARGET_FILE_DIR:Morfin>/music"
  VERBATIM)
