# SPDX-License-Identifier: GPL-3.0-only
include_guard(GLOBAL)
find_package(Python3 REQUIRED COMPONENTS Interpreter)
find_package(Git REQUIRED)

set(SCO_CORE_DIR "" CACHE PATH "Clean sco-core checkout (defaults to external/sco-core)")
if(SCO_CORE_DIR)
  set(_sco_core "${SCO_CORE_DIR}")
elseif(NOT "$ENV{SCO_CORE_DIR}" STREQUAL "")
  file(TO_CMAKE_PATH "$ENV{SCO_CORE_DIR}" _sco_core)
else()
  set(_sco_core "${CMAKE_CURRENT_LIST_DIR}/../external/sco-core")
endif()
get_filename_component(SCO_CORE_CHECKOUT "${_sco_core}" REALPATH BASE_DIR "${CMAKE_SOURCE_DIR}")
if(NOT EXISTS "${SCO_CORE_CHECKOUT}/sdk/package.py")
  message(FATAL_ERROR "No sco-core checkout at ${SCO_CORE_CHECKOUT}; run git submodule update --init or set SCO_CORE_DIR")
endif()
file(STRINGS "${SCO_CORE_CHECKOUT}/sdk/VERSION" SCO_SDK_VERSION LIMIT_COUNT 1)
file(STRINGS "${SCO_CORE_CHECKOUT}/sdk/DEVELOPMENT_VERSION" SCO_SDK_DEVELOPMENT_VERSION LIMIT_COUNT 1)
message(STATUS "sc-mp Core SDK ${SCO_SDK_VERSION}, development kit ${SCO_SDK_DEVELOPMENT_VERSION}: ${SCO_CORE_CHECKOUT}")

# Reconfigure an existing build after advancing the gitlink or switching a local Core branch.
foreach(_git_input HEAD index)
  execute_process(COMMAND "${GIT_EXECUTABLE}" rev-parse --path-format=absolute --git-path "${_git_input}"
    WORKING_DIRECTORY "${SCO_CORE_CHECKOUT}" OUTPUT_VARIABLE _sco_git_path OUTPUT_STRIP_TRAILING_WHITESPACE
    COMMAND_ERROR_IS_FATAL ANY)
  set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS "${_sco_git_path}")
endforeach()
execute_process(COMMAND "${GIT_EXECUTABLE}" symbolic-ref -q HEAD WORKING_DIRECTORY "${SCO_CORE_CHECKOUT}"
  RESULT_VARIABLE _sco_ref_result OUTPUT_VARIABLE _sco_ref OUTPUT_STRIP_TRAILING_WHITESPACE)
if(_sco_ref_result EQUAL 0)
  execute_process(COMMAND "${GIT_EXECUTABLE}" rev-parse --path-format=absolute --git-path "${_sco_ref}"
    WORKING_DIRECTORY "${SCO_CORE_CHECKOUT}" OUTPUT_VARIABLE _sco_git_path OUTPUT_STRIP_TRAILING_WHITESPACE
    COMMAND_ERROR_IS_FATAL ANY)
  set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS "${_sco_git_path}")
endif()

include("${CMAKE_CURRENT_LIST_DIR}/VerifyExtractedKit.cmake")
function(sc_mp_build_core_kit profile prefix)
  execute_process(
    COMMAND "${Python3_EXECUTABLE}" -B "${CMAKE_CURRENT_FUNCTION_LIST_DIR}/../tools/build_core_kit.py"
            --core "${SCO_CORE_CHECKOUT}" --profile "${profile}" --out "${CMAKE_BINARY_DIR}/_sdk"
    OUTPUT_VARIABLE _kit OUTPUT_STRIP_TRAILING_WHITESPACE COMMAND_ERROR_IS_FATAL ANY)
  string(JSON _path GET "${_kit}" path)
  string(JSON _inventory GET "${_kit}" inventory)
  sc_mp_verify_extracted_kit("${_path}" "${_inventory}" "${profile} development kit")
  string(JSON _commit GET "${_kit}" commit)
  string(JSON _compatibility GET "${_kit}" compatibility)
  set(${prefix}_ROOT "${_path}" PARENT_SCOPE)
  set(${prefix}_COMMIT "${_commit}" PARENT_SCOPE)
  set(${prefix}_COMPATIBILITY "${_compatibility}" PARENT_SCOPE)
endfunction()
