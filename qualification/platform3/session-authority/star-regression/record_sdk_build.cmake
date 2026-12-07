# SPDX-License-Identifier: GPL-3.0-only
# Called only after CMake has built the named STAR target.
execute_process(
  COMMAND "${python}" -B "${CMAKE_CURRENT_LIST_DIR}/source_identity.py" "${source_dir}"
  OUTPUT_VARIABLE built_source OUTPUT_STRIP_TRAILING_WHITESPACE COMMAND_ERROR_IS_FATAL ANY)
if(NOT built_source STREQUAL configured_source)
  message(FATAL_ERROR "sc-mp source tree changed after configuration; configure a fresh STAR build")
endif()
file(SHA256 "${artifact}" artifact_hash)
file(SHA256 "${kit}/SHA256SUMS" inventory_hash)
file(SHA256 "${kit}/COMPATIBILITY.json" compatibility_hash)
file(SHA256 "${cache}" cache_hash)
file(WRITE "${stamp}.tmp"
  "${artifact}\n${artifact_hash}\n${inventory_hash}\n${compatibility_hash}\n${cache_hash}\n${built_source}\n")
file(RENAME "${stamp}.tmp" "${stamp}")
