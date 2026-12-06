# SPDX-License-Identifier: GPL-3.0-only
# The relay builds only the network portion of Core's development source kit.
sc_mp_build_core_kit(core-source SCO_CORE_SOURCE)
if(NOT SCO_CORE_SOURCE_COMMIT STREQUAL SCO_SDK_COMMIT)
  message(FATAL_ERROR "sco-core moved while building the plugin SDK and relay source kit; configure again")
endif()

set(SCO_GAME_SC OFF CACHE BOOL "the relay never builds the game pack" FORCE)
set(SCO_BUILD_TESTS OFF CACHE BOOL "the kit's own tests are not part of this build" FORCE)
add_subdirectory("${SCO_CORE_SOURCE_ROOT}" sco-core-source EXCLUDE_FROM_ALL)

# These two files only need the kit's headers, so one compiled copy serves the server, its tests and the program.
add_library(sco_relay_sockets STATIC
  "${SCO_CORE_SOURCE_ROOT}/src/net/udp_$<IF:$<BOOL:${WIN32}>,win,posix>.cpp"
  "${SCO_CORE_SOURCE_ROOT}/src/net/scope.cpp")
target_include_directories(sco_relay_sockets PUBLIC "${SCO_CORE_SOURCE_ROOT}/include")
if(MSVC)
  target_compile_options(sco_relay_sockets PRIVATE /W4 $<$<BOOL:${SCO_WERROR}>:/WX>)
  target_link_libraries(sco_relay_sockets PUBLIC ws2_32)
else()
  target_compile_options(sco_relay_sockets PRIVATE -Wall -Wextra $<$<BOOL:${SCO_WERROR}>:-Werror>)
endif()
set_target_properties(sco_relay_sockets PROPERTIES CXX_STANDARD 20 CXX_STANDARD_REQUIRED ON CXX_EXTENSIONS OFF)
