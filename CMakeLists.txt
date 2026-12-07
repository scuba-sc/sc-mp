# SPDX-License-Identifier: GPL-3.0-only
cmake_minimum_required(VERSION 3.20)

# Reject compiler-option injection before project() runs its compiler identification probes. The relay defaults on
# for Windows/Linux; explicit plugin-only builds keep their normal toolchain options.
if(DEFINED SC_MP_BUILD_RELAY)
  if(SC_MP_BUILD_RELAY)
    include("${CMAKE_CURRENT_LIST_DIR}/server/tools/check-compiler-bootstrap.cmake")
  endif()
elseif(CMAKE_HOST_SYSTEM_NAME STREQUAL "Linux" OR CMAKE_HOST_SYSTEM_NAME STREQUAL "Windows" OR
       CMAKE_SYSTEM_NAME STREQUAL "Linux" OR CMAKE_SYSTEM_NAME STREQUAL "Windows")
  include("${CMAKE_CURRENT_LIST_DIR}/server/tools/check-compiler-bootstrap.cmake")
endif()

# The MSVC LIB environment variable can select linker inputs before the post-project guard can identify the selected
# compiler and SDK roots. For relay builds, keep it out of CMake's compiler/ABI probes; those probes only need to
# compile objects into a static library. Restore the developer environment immediately after project() so the
# guard can validate and snapshot its legitimate paths before any product target is built.
set(_sc_mp_relay_requested_before_project FALSE)
if(DEFINED SC_MP_BUILD_RELAY)
  if(SC_MP_BUILD_RELAY)
    set(_sc_mp_relay_requested_before_project TRUE)
  endif()
elseif(CMAKE_HOST_SYSTEM_NAME STREQUAL "Windows")
  set(_sc_mp_relay_requested_before_project TRUE)
endif()
if(_sc_mp_relay_requested_before_project AND CMAKE_HOST_SYSTEM_NAME STREQUAL "Windows" AND
   NOT "$ENV{LIB}" STREQUAL "")
  set(_sc_mp_relay_preproject_lib "$ENV{LIB}")
  unset(ENV{LIB})
  if(DEFINED CMAKE_TRY_COMPILE_TARGET_TYPE)
    set(_sc_mp_preproject_try_compile_type_was_set TRUE)
    set(_sc_mp_preproject_try_compile_type "${CMAKE_TRY_COMPILE_TARGET_TYPE}")
  else()
    set(_sc_mp_preproject_try_compile_type_was_set FALSE)
  endif()
  set(CMAKE_TRY_COMPILE_TARGET_TYPE STATIC_LIBRARY)
  set(_sc_mp_restore_preproject_lib TRUE)
endif()

project(sc-mp LANGUAGES C CXX)

if(_sc_mp_restore_preproject_lib)
  set(ENV{LIB} "${_sc_mp_relay_preproject_lib}")
  if(_sc_mp_preproject_try_compile_type_was_set)
    set(CMAKE_TRY_COMPILE_TARGET_TYPE "${_sc_mp_preproject_try_compile_type}")
  else()
    unset(CMAKE_TRY_COMPILE_TARGET_TYPE)
  endif()
endif()
set(CMAKE_MSVC_RUNTIME_LIBRARY "MultiThreaded$<$<CONFIG:Debug>:Debug>")

# Clang may load configuration files from machine-specific locations, and those files may add include or link inputs.
# Disable default configuration loading for every Clang compile and link command in this build.
if(CMAKE_C_COMPILER_ID MATCHES "Clang")
  add_compile_options("$<$<COMPILE_LANGUAGE:C>:--no-default-config>")
  add_link_options("$<$<LINK_LANGUAGE:C>:--no-default-config>")
endif()
if(CMAKE_CXX_COMPILER_ID MATCHES "Clang")
  add_compile_options("$<$<COMPILE_LANGUAGE:CXX>:--no-default-config>")
  add_link_options("$<$<LINK_LANGUAGE:CXX>:--no-default-config>")
endif()

option(SC_MP_BUILD_TESTS "Build the workflow test and the sco-plugin-check gate" ON)
# The relay uses only the core-source kit's Windows/POSIX socket implementations.
if(WIN32 OR CMAKE_SYSTEM_NAME STREQUAL "Linux")
  set(_sc_mp_relay_default ON)
else()
  set(_sc_mp_relay_default OFF)
endif()
option(SC_MP_BUILD_RELAY "Build the relay server from the Core development source kit" ${_sc_mp_relay_default})
if(SC_MP_BUILD_RELAY)
  set(SCO_RELAY_COMPILER_ENVIRONMENT_SNAPSHOT "${CMAKE_BINARY_DIR}/sco-relay-compiler-environment.txt")
  include("${CMAKE_CURRENT_LIST_DIR}/server/tools/check-compiler-environment.cmake")
endif()
if(SC_MP_BUILD_RELAY AND SC_MP_BUILD_TESTS AND CMAKE_SYSTEM_NAME STREQUAL "Linux")
  # The relay's boundary check audits the compiler inputs CMake actually generated, including source-specific flags.
  set(CMAKE_EXPORT_COMPILE_COMMANDS ON)
endif()
if(SC_MP_BUILD_RELAY AND NOT WIN32 AND NOT CMAKE_SYSTEM_NAME STREQUAL "Linux")
  message(FATAL_ERROR "SC_MP_BUILD_RELAY requires Windows or Linux")
endif()

include("${CMAKE_CURRENT_LIST_DIR}/cmake/ScoSdk.cmake")
sc_mp_build_core_kit(legacy SCO_SDK)
set(SCO_SDK_INCLUDE_DIR "${SCO_SDK_ROOT}/include")

if(SC_MP_BUILD_TESTS)
  enable_testing()
  set(SCO_WORKFLOW_TESTS ON)
endif()

add_subdirectory(plugins/multiplayer)

if(SC_MP_BUILD_TESTS)
  set(_mp_manifest_test "${CMAKE_CURRENT_LIST_DIR}/tools/check_plugin_manifest.cmake")
  add_test(NAME multiplayer-plugin-manifest-staged
    COMMAND "${CMAKE_COMMAND}"
      "-DSC_MP_PLUGIN_DIR=${CMAKE_BINARY_DIR}/plugins/multiplayer"
      "-DSC_MP_EXPECTED_MODULE=$<TARGET_FILE_NAME:sc-offline-multiplayer>"
      -P "${_mp_manifest_test}")
  add_test(NAME multiplayer-plugin-manifest-source
    COMMAND "${CMAKE_COMMAND}"
      "-DSC_MP_SOURCE_PLUGIN_DIR=${CMAKE_CURRENT_SOURCE_DIR}/plugins/multiplayer"
      -DSC_MP_EXPECTED_SOURCE_MODULE=multiplayer.dll
      -DSC_MP_TEST_SOURCE=ON
      -P "${_mp_manifest_test}")
    add_test(NAME multiplayer-plugin-manifest-installed
      COMMAND "${CMAKE_COMMAND}"
        "-DSC_MP_BUILD_DIR=${CMAKE_BINARY_DIR}"
        "-DSC_MP_PYTHON=${Python3_EXECUTABLE}"
        "-DSC_MP_EXPECTED_MODULE=$<TARGET_FILE_NAME:sc-offline-multiplayer>"
        "-DSC_MP_CONFIG=$<CONFIG>"
        -DSC_MP_TEST_INSTALL=ON
        -P "${_mp_manifest_test}")
    add_test(NAME multiplayer-plugin-manifest-install-safety
      COMMAND "${Python3_EXECUTABLE}" "${CMAKE_CURRENT_LIST_DIR}/tools/test_manifest_install_safety.py"
        "${CMAKE_COMMAND}" "${_mp_manifest_test}" "${CMAKE_BINARY_DIR}"
        "$<TARGET_FILE_NAME:sc-offline-multiplayer>" "$<CONFIG>")
endif()

if(SC_MP_BUILD_RELAY)
  include("${CMAKE_CURRENT_LIST_DIR}/cmake/ScoCoreSource.cmake")
  add_subdirectory(server)
  add_custom_target(sco_relay_link_directive_check
    COMMAND "${CMAKE_COMMAND}"
            "-DSCO_RELAY_ROOT=${CMAKE_CURRENT_LIST_DIR}"
            -P "${CMAKE_CURRENT_LIST_DIR}/server/tools/check-no-implicit-link-directives.cmake"
    VERBATIM)
  add_dependencies(sco_net sco_relay_link_directive_check)
  add_dependencies(sco_relay_sockets sco_relay_link_directive_check)
  add_dependencies(sco_relay_server sco_relay_link_directive_check)
  add_dependencies(sco-relay sco_relay_link_directive_check)
  add_custom_target(sco_relay_compiler_environment_check
    COMMAND "${CMAKE_COMMAND}"
            "-DSCO_RELAY_COMPILER_ENVIRONMENT_SNAPSHOT=${SCO_RELAY_COMPILER_ENVIRONMENT_SNAPSHOT}"
            "-DSCO_RELAY_COMPILER_ID=${CMAKE_CXX_COMPILER_ID}"
            "-DSCO_RELAY_CMAKE_GENERATOR=${CMAKE_GENERATOR}"
            "-DSCO_RELAY_MSVC_IDE_BUILD=${SCO_RELAY_MSVC_IDE_BUILD}"
            "-DSCO_RELAY_MSVC_EMPTY_LIB_PROBE=${SCO_RELAY_MSVC_EMPTY_LIB_PROBE}"
            "-DSCO_RELAY_CMAKE_CACHE=${CMAKE_BINARY_DIR}/CMakeCache.txt"
            -P "${CMAKE_CURRENT_LIST_DIR}/server/tools/check-compiler-environment.cmake"
    VERBATIM)
  add_dependencies(sco_net sco_relay_compiler_environment_check)
  add_dependencies(sco_relay_sockets sco_relay_compiler_environment_check)
  add_dependencies(sco_relay_server sco_relay_compiler_environment_check)
  add_dependencies(sco-relay sco_relay_compiler_environment_check)
  if(CMAKE_SYSTEM_NAME STREQUAL "Linux")
    add_executable(route-b-lab-player EXCLUDE_FROM_ALL
      qualification/platform3/community-internet/transport/lab_player.cpp)
    target_link_libraries(route-b-lab-player PRIVATE sco_net sco_relay_sockets)
    target_compile_options(route-b-lab-player PRIVATE -Wall -Wextra -Werror)
    set_target_properties(route-b-lab-player PROPERTIES CXX_STANDARD 20
      CXX_STANDARD_REQUIRED ON CXX_EXTENSIONS OFF)
  endif()
elseif(NOT WIN32 AND NOT CMAKE_SYSTEM_NAME STREQUAL "Linux")
  message(STATUS "sc-mp: relay unsupported on ${CMAKE_SYSTEM_NAME}")
else()
  message(STATUS "sc-mp: the relay server (server/) is not built (SC_MP_BUILD_RELAY is off)")
endif()

if(SC_MP_BUILD_TESTS)

  # Use the SDK checker built from the same Core commit as the plugin headers.
  set(_check_src "${SCO_SDK_ROOT}/tools/sco-plugin-check.c")
  if(NOT EXISTS "${_check_src}")
    message(FATAL_ERROR "SDK has no tools/sco-plugin-check.c: ${_check_src}")
  endif()
  add_executable(sco-plugin-check "${_check_src}")
  target_include_directories(sco-plugin-check PRIVATE "${SCO_SDK_INCLUDE_DIR}")
  set_target_properties(sco-plugin-check PROPERTIES C_STANDARD 11 C_STANDARD_REQUIRED ON)
  if(MSVC)
    # C5105: older Windows SDK headers trip the C11 preprocessor (winbase.h); not our code.
    target_compile_options(sco-plugin-check PRIVATE /W4 /WX /wd5105 /D_CRT_SECURE_NO_WARNINGS)
  else()
    target_compile_options(sco-plugin-check PRIVATE -Wall -Wextra -Werror)
    target_link_libraries(sco-plugin-check PRIVATE ${CMAKE_DL_LIBS})
  endif()

  # Check the staged plugin folder with the Windows SDK loader checker.
  if(WIN32)
    add_test(NAME multiplayer-plugin-check
      COMMAND sco-plugin-check "${CMAKE_BINARY_DIR}/plugins/multiplayer")
    set_tests_properties(multiplayer-plugin-check PROPERTIES TIMEOUT 60)
  endif()
endif()
