# SPDX-License-Identifier: GPL-3.0-only
cmake_minimum_required(VERSION 3.20)
if(CMAKE_SOURCE_DIR STREQUAL CMAKE_CURRENT_SOURCE_DIR)
  project(sc-offline-multiplayer LANGUAGES CXX)
  set(CMAKE_MSVC_RUNTIME_LIBRARY "MultiThreaded$<$<CONFIG:Debug>:Debug>")
  include("${CMAKE_CURRENT_LIST_DIR}/../../cmake/ScoSdk.cmake")
  sc_mp_build_core_kit(legacy SCO_SDK)
  set(SCO_SDK_INCLUDE_DIR "${SCO_SDK_ROOT}/include")
endif()
foreach(header sco_api.h sc_private_session.h sc_spatial.h sc_game_spatial.h sco_storage.h sco_net.h sco_widgets.h sco_ui.h sc_actors.h sc_entities.h sc_vehicles.h)
  if(NOT EXISTS "${SCO_SDK_INCLUDE_DIR}/${header}")
    message(FATAL_ERROR "Required SDK header missing: ${header}")
  endif()
endforeach()

# The manifest advertises the same selected SDK ABI as sco_plugin_query.
foreach(_component MAJOR MINOR)
  file(STRINGS "${SCO_SDK_INCLUDE_DIR}/sco_api.h" _define
       REGEX "^#define[ \t]+SCO_API_${_component}[ \t]+[0-9]+([ \t]|$)")
  if(NOT _define MATCHES "^#define[ \t]+SCO_API_${_component}[ \t]+([0-9]+)([ \t][^;]*)?$")
    message(FATAL_ERROR "Cannot read SCO_API_${_component} from the selected Core header")
  endif()
  set(_abi_${_component} "${CMAKE_MATCH_1}")
endforeach()
set(SC_MP_PLUGIN_ABI "${_abi_MAJOR}.${_abi_MINOR}")

add_library(sc-offline-multiplayer MODULE multiplayer.cpp sc_bridge/client.cpp)
target_include_directories(sc-offline-multiplayer PRIVATE "${SCO_SDK_INCLUDE_DIR}")
target_compile_features(sc-offline-multiplayer PRIVATE cxx_std_20)
if(WIN32)
  target_link_libraries(sc-offline-multiplayer PRIVATE ws2_32)
endif()
set_target_properties(sc-offline-multiplayer PROPERTIES PREFIX "" OUTPUT_NAME "multiplayer"
  CXX_VISIBILITY_PRESET hidden VISIBILITY_INLINES_HIDDEN ON
  LIBRARY_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/plugins/multiplayer/$<0:>"
  RUNTIME_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/plugins/multiplayer/$<0:>")
if(MSVC)
  target_compile_options(sc-offline-multiplayer PRIVATE /W4 /WX /permissive-)
else()
  target_compile_options(sc-offline-multiplayer PRIVATE -Wall -Wextra -Werror)
  # The source packs statements on one line (`if(x) return;const auto y=...;`); GCC flags that style.
  target_compile_options(sc-offline-multiplayer PRIVATE -Wno-misleading-indentation)
  if(APPLE)
    target_link_options(sc-offline-multiplayer PRIVATE -Wl,-undefined,error)
  else()
    target_link_options(sc-offline-multiplayer PRIVATE -Wl,--no-undefined)
  endif()
endif()
set(SC_MP_PLUGIN_ENTRY "multiplayer${CMAKE_SHARED_MODULE_SUFFIX}")
configure_file(plugin.ini.in "${CMAKE_BINARY_DIR}/plugins/multiplayer/plugin.ini" @ONLY)
install(TARGETS sc-offline-multiplayer LIBRARY DESTINATION data/plugins/multiplayer COMPONENT multiplayer
  RUNTIME DESTINATION data/plugins/multiplayer COMPONENT multiplayer)
install(FILES "${CMAKE_BINARY_DIR}/plugins/multiplayer/plugin.ini"
  DESTINATION data/plugins/multiplayer COMPONENT multiplayer)

# Bridge self-test: config parsing + a live protocol round trip. Needs an sc-server to talk to at
# run time; with none it fails fast, so it is opt-in.
option(SCO_BRIDGE_SELFTEST "Build the sc-server bridge self-test" OFF)
if(SCO_BRIDGE_SELFTEST)
  enable_testing()
  add_executable(sc-bridge-selftest sc_bridge/bridge_selftest.cpp sc_bridge/client.cpp)
  target_compile_features(sc-bridge-selftest PRIVATE cxx_std_20)
  if(WIN32)
    target_link_libraries(sc-bridge-selftest PRIVATE ws2_32)
  endif()
  add_test(NAME sc-bridge-selftest COMMAND sc-bridge-selftest 127.0.0.1 7777)
  set_tests_properties(sc-bridge-selftest PROPERTIES TIMEOUT 30)
endif()

option(SCO_WORKFLOW_TESTS "Build narrow synthetic multiplayer module workflow" OFF)
if(SCO_WORKFLOW_TESTS)
  # The probe needs an independently running rules host; build it but don't register it with CTest.
  add_executable(ipc-live-probe ../../tools/ipc_live_probe.cpp)
  target_compile_features(ipc-live-probe PRIVATE cxx_std_20)
  target_include_directories(ipc-live-probe PRIVATE "${SCO_SDK_INCLUDE_DIR}")
  target_link_libraries(ipc-live-probe PRIVATE ${CMAKE_DL_LIBS})
  add_dependencies(ipc-live-probe sc-offline-multiplayer)

  enable_testing()
  add_executable(multiplayer-module-test ../../tools/multiplayer_workflow_test.cpp)
  target_compile_features(multiplayer-module-test PRIVATE cxx_std_20)
  target_include_directories(multiplayer-module-test PRIVATE "${SCO_SDK_INCLUDE_DIR}")
  target_link_libraries(multiplayer-module-test PRIVATE ${CMAKE_DL_LIBS})
  if(WIN32)
    target_link_libraries(multiplayer-module-test PRIVATE ws2_32)
  endif()
  add_dependencies(multiplayer-module-test sc-offline-multiplayer)
  add_test(NAME multiplayer-module-workflow COMMAND multiplayer-module-test $<TARGET_FILE:sc-offline-multiplayer>)
  set_tests_properties(multiplayer-module-workflow PROPERTIES TIMEOUT 60)

  if(SCO_BRIDGE_SELFTEST)
    get_filename_component(_star_source_dir "${CMAKE_CURRENT_SOURCE_DIR}/../.." ABSOLUTE)
    set(_star_regression_dir "${_star_source_dir}/qualification/platform3/session-authority/star-regression")
    execute_process(
      COMMAND "${Python3_EXECUTABLE}" -B "${_star_regression_dir}/source_identity.py" "${_star_source_dir}"
      OUTPUT_VARIABLE _star_source_identity OUTPUT_STRIP_TRAILING_WHITESPACE COMMAND_ERROR_IS_FATAL ANY)
    foreach(_star_target sc-offline-multiplayer sc-bridge-selftest ipc-live-probe multiplayer-module-test)
      set(_star_stamp "${CMAKE_BINARY_DIR}/star-regression-$<CONFIG>-${_star_target}.txt")
      add_custom_command(TARGET ${_star_target} POST_BUILD
        COMMAND "${CMAKE_COMMAND}"
          "-Dartifact=$<TARGET_FILE:${_star_target}>" "-Dkit=${SCO_SDK_ROOT}"
          "-Dcache=${CMAKE_BINARY_DIR}/CMakeCache.txt" "-Dstamp=${_star_stamp}"
          "-Dpython=${Python3_EXECUTABLE}" "-Dsource_dir=${_star_source_dir}"
          "-Dconfigured_source=${_star_source_identity}"
          -P "${_star_regression_dir}/record_sdk_build.cmake"
        BYPRODUCTS "${_star_stamp}"
        VERBATIM)
    endforeach()
  endif()

  # The motion test loads this module and, when SCO_MOTION_BASELINE_DIR holds the unmodified sc-offline #126
  # multiplayer.cpp and multiplayer_wire.h (git show 481b99e:plugins/multiplayer/...), that one too, builds the
  # same synthetic path for both and compares their ghosts. The unmodified module is built without warnings
  # shown: it is not this change's code.
  set(SCO_MOTION_BASELINE_DIR "" CACHE PATH "Folder with the unmodified multiplayer.cpp and multiplayer_wire.h the motion test compares against")
  find_package(Threads REQUIRED)
  add_executable(multiplayer-motion-test ../../tools/multiplayer_motion_test.cpp)
  target_compile_features(multiplayer-motion-test PRIVATE cxx_std_20)
  target_include_directories(multiplayer-motion-test PRIVATE "${SCO_SDK_INCLUDE_DIR}")
  target_link_libraries(multiplayer-motion-test PRIVATE ${CMAKE_DL_LIBS} Threads::Threads)
  add_dependencies(multiplayer-motion-test sc-offline-multiplayer)
  set(SCO_MOTION_MODULES $<TARGET_FILE:sc-offline-multiplayer>)
  if(SCO_MOTION_BASELINE_DIR)
    if(NOT EXISTS "${SCO_MOTION_BASELINE_DIR}/multiplayer.cpp" OR NOT EXISTS "${SCO_MOTION_BASELINE_DIR}/multiplayer_wire.h")
      message(FATAL_ERROR "SCO_MOTION_BASELINE_DIR needs the unmodified multiplayer.cpp and multiplayer_wire.h")
    endif()
    add_library(sc-offline-multiplayer-unmodified MODULE "${SCO_MOTION_BASELINE_DIR}/multiplayer.cpp")
    target_include_directories(sc-offline-multiplayer-unmodified PRIVATE "${SCO_SDK_INCLUDE_DIR}")
    target_compile_features(sc-offline-multiplayer-unmodified PRIVATE cxx_std_20)
    set_target_properties(sc-offline-multiplayer-unmodified PROPERTIES PREFIX "" OUTPUT_NAME "multiplayer_unmodified"
      CXX_VISIBILITY_PRESET hidden VISIBILITY_INLINES_HIDDEN ON
      LIBRARY_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/plugins/multiplayer-unmodified/$<0:>"
      RUNTIME_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/plugins/multiplayer-unmodified/$<0:>")
    if(NOT MSVC)
      target_compile_options(sc-offline-multiplayer-unmodified PRIVATE -w)
    endif()
    add_dependencies(multiplayer-motion-test sc-offline-multiplayer-unmodified)
    list(APPEND SCO_MOTION_MODULES $<TARGET_FILE:sc-offline-multiplayer-unmodified>)
  endif()
  add_test(NAME multiplayer-motion COMMAND multiplayer-motion-test ${SCO_MOTION_MODULES})
  set_tests_properties(multiplayer-motion PROPERTIES TIMEOUT 120)
endif()
