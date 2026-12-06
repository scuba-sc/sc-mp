# SPDX-License-Identifier: GPL-3.0-only
# Called only after CMake has built the named STAR target.
file(SHA256 "${artifact}" artifact_hash)
file(SHA256 "${kit}/SHA256SUMS" inventory_hash)
file(SHA256 "${kit}/COMPATIBILITY.json" compatibility_hash)
file(SHA256 "${cache}" cache_hash)
file(WRITE "${stamp}.tmp"
  "${artifact}\n${artifact_hash}\n${inventory_hash}\n${compatibility_hash}\n${cache_hash}\n")
file(RENAME "${stamp}.tmp" "${stamp}")
