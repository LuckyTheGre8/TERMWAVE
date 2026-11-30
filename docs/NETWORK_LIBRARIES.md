# NAS & Network Music Libraries

Termwave supports network-hosted music libraries alongside local offline folders while strictly preserving offline local playback whenever network shares or servers are unavailable.

## 1. Supported Network Protocols & Mounts

### WebDAV (`http://`, `https://`, `webdav://`, `webdavs://`)
- **Discovery (`PROPFIND`):** `src/library/network.rs` traverses remote WebDAV collections via RFC 4918 `PROPFIND` (`Depth: 1`) with bounded recursion (`max_depth`), hidden-entry filtering, cycle detection, and optional HTTP Basic Authentication.
- **Remote Metadata Indexing:** When `extract_remote_metadata` is enabled, Termwave probes remote FLAC headers progressively through `HttpStreamSource` without downloading complete audio files and indexes artist/album/track tags and technical stream properties into SQLite.
- **Streaming Playback:** Remote WebDAV tracks stream through `NetworkFileSource` -> `HttpStreamSource` -> `BufferedStreamSource`, enabling progressive decoding, HTTP `Range` seeking (when `Accept-Ranges: bytes` is advertised), and bounded disconnect recovery.

### SMB / CIFS / Windows UNC Shares (`\\server\share`, `smb://`, `/mnt/nas`)
- **Windows:** UNC paths (`\\server\share\Music`) and `smb://server/share/Music` URIs (mapped automatically to UNC paths via `resolve_smb_uri`) are accessed through OS filesystem/network share handles without extra system libraries.
- **Linux / POSIX:** Mounted SMB/CIFS/NFS/GVFS directories (e.g. `/mnt/nas/music` or `/run/user/$UID/gvfs/smb-share:...`) are scanned and played as `SourceKind::NetworkFile`. Unmounted `smb://` URIs fail cleanly with `AudioError::NetworkUnavailable` guiding users to mount the share or configure a WebDAV endpoint.

## 2. Offline & Resilience Guarantees

1. **Unavailable Locations Never Abort Local Playback:** `NetworkFileSource::open` maps disconnected shares, timeouts, permission errors, and unreachable servers into `AudioError::NetworkUnavailable`. Single-file local playback (`LocalFileSource`) remains 100% isolated.
2. **Cached Library Preservation:** During `index_network_library`, only reachable roots (`available_root_prefixes`) are reconciled for missing-file pruning. Tracks belonging to offline network roots and all local tracks remain safely preserved in SQLite.
