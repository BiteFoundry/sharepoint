//! Static MCP tool catalog (20 SharePoint & OneDrive tools).

use serde_json::{json, Value};

pub fn tool_catalog() -> Vec<Value> {
    vec![
        tool_def("whoami", "Show current Microsoft 365 user identity, persona, and OAuth scope diagnostics", json!({ "type": "object", "properties": {} })),
        tool_def("list_sites", "List followed and discovered SharePoint sites. Makes one or two Graph requests (followed sites, then the site search); offline: true reads the cache without a request.", json!({
            "type": "object",
            "properties": {
                "search": { "type": "string", "description": "Filter sites by name or keyword substring" },
                "limit": { "type": "integer", "description": "Maximum sites to return (default 50)" },
                "offline": { "type": "boolean", "description": "Read local SQLite cache only without Graph requests" }
            }
        })),
        tool_def("list_drives", "List Personal OneDrive and SharePoint document libraries. Without site, scans up to 200 followed and discovered sites, one Graph request per site, which can take many seconds; pass site, or offline: true to read the cache.", json!({
            "type": "object",
            "properties": {
                "site": { "type": "string", "description": "Site ID, display name, or URL to scope drive discovery" },
                "offline": { "type": "boolean", "description": "Read local SQLite cache only without Graph requests" }
            }
        })),
        tool_def("list_files", "List files and folders inside a OneDrive or SharePoint drive. One Graph request per 200 items; offline: true reads the cache.", json!({
            "type": "object",
            "properties": {
                "drive": { "type": "string", "description": "Drive ID, library name, or \"me\" for Personal OneDrive" },
                "site": { "type": "string", "description": "SharePoint site ID, name, or URL to resolve drive" },
                "parent_id": { "type": "string", "description": "Folder item ID to list (omit for drive root)" },
                "path": { "type": "string", "description": "Drive-relative folder path such as /Docs (alternative to parent_id)" },
                "limit": { "type": "integer", "description": "Maximum items (default 100). has_more reports whether the folder holds more." },
                "offline": { "type": "boolean", "description": "Read local SQLite cache only without Graph requests" },
                "compact": { "type": "boolean", "description": "Return the drive ID and core item fields" }
            }
        })),
        tool_def("get_file_info", "Get metadata for a file or folder by item_id or path. Defaults to compact: true (omits custom library columns listed in omitted.list_item_fields); pass fields: [...] for selective columns/hashes or compact: false for all fields.", json!({
            "type": "object",
            "properties": {
                "item_id": { "type": "string", "description": "Target file or folder item ID (alternative to path)" },
                "path": { "type": "string", "description": "Drive-relative item path such as /Docs/report.pdf (alternative to item_id)" },
                "drive": { "type": "string", "description": "Drive ID, library name, or \"me\" for Personal OneDrive" },
                "site": { "type": "string", "description": "SharePoint site ID, name, or URL to resolve drive" },
                "offline": { "type": "boolean", "description": "Read local SQLite cache only without Graph requests" },
                "compact": { "type": "boolean", "description": "Default true: core item fields, eTag, omitted field names and a hint. Pass false for every field, or pass fields: [...] to select specific fields or custom library columns." },
                "fields": { "type": "array", "items": { "type": "string" }, "description": "Selective field projection matching standard DriveItem fields (description, hashes, created_by, web_url, list_item_fields, etc.) and case-insensitive custom SharePoint document library column names." }
            }
        })),
        tool_def("read_text_file", "Read UTF-8 or BOM-marked UTF-16 text up to the original byte cap. Downloads at most max_bytes (default 256 KiB). Use download_file for binary files.", json!({
            "type": "object",
            "properties": {
                "item_id": { "type": "string", "description": "Target file item ID (alternative to path)" },
                "path": { "type": "string", "description": "Drive-relative file path such as /Docs/notes.md (alternative to item_id)" },
                "drive": { "type": "string", "description": "Drive ID, library name, or \"me\" for Personal OneDrive" },
                "site": { "type": "string", "description": "SharePoint site ID, name, or URL to resolve drive" },
                "max_bytes": { "type": "integer", "description": "Maximum bytes to download and decode (default 262144)" }
            }
        })),
        tool_def("download_file", "Download a OneDrive or SharePoint file to local disk, returning { ok, path, file_name, mime_type, size_bytes, is_image, drive_id, item_id, e_tag, c_tag }. Transfers the whole file, so the call takes longer as the file grows.", json!({
            "type": "object",
            "properties": {
                "item_id": { "type": "string", "description": "Target file item ID (alternative to path)" },
                "path": { "type": "string", "description": "Drive-relative file path such as /Docs/deck.pptx (alternative to item_id)" },
                "drive": { "type": "string", "description": "Drive ID, library name, or \"me\" for Personal OneDrive" },
                "site": { "type": "string", "description": "SharePoint site ID, name, or URL to resolve drive" },
                "dir": { "type": "string", "description": "Local destination directory path (uses configured download directory if omitted)" }
            }
        })),
        tool_def("upload_file", "Upload a local file, base64 bytes, or text content. Files at least 4 MiB and conditional replacements use an upload session, which sends the file in chunks of about 3 MiB, one request each.", json!({
            "type": "object",
            "properties": {
                "local_path": { "type": "string", "description": "Local file path to upload (alternative to content_base64 or content_text)" },
                "file_name": { "type": "string", "description": "Remote file name (required for content_base64/content_text; overrides local_path name)" },
                "content_base64": { "type": "string", "description": "Standard base64-encoded file bytes (requires file_name)" },
                "content_text": { "type": "string", "description": "UTF-8 text content to upload (requires file_name)" },
                "drive": { "type": "string", "description": "Drive ID, library name, or \"me\" for Personal OneDrive" },
                "site": { "type": "string", "description": "SharePoint site ID, name, or URL to resolve drive" },
                "parent_id": { "type": "string", "description": "Folder item ID, or a path starting with / such as /Team Docs" },
                "item_id": { "type": "string", "description": "Existing file item ID to overwrite directly in place" },
                "if_match": { "type": "string", "description": "eTag precondition for replacement via an upload session at any size" },
                "conflict_behavior": { "type": "string", "enum": ["replace", "fail", "rename"], "description": "Behavior when file name exists: \"replace\", \"rename\", or \"fail\"" }
            }
        })),
        tool_def("create_folder", "Create a new folder inside OneDrive or a SharePoint document library. Writes to the remote drive and updates cache.", json!({
            "type": "object",
            "required": ["name"],
            "properties": {
                "name": { "type": "string", "description": "New folder name to create inside parent_id or drive root" },
                "drive": { "type": "string", "description": "Drive ID, library name, or \"me\" for Personal OneDrive" },
                "site": { "type": "string", "description": "SharePoint site ID, name, or URL to resolve drive" },
                "parent_id": { "type": "string", "description": "Folder item ID, or a path starting with / such as /Team Docs" }
            }
        })),
        tool_def("move_or_rename_item", "Rename and/or move a OneDrive or SharePoint item to another folder. Updates the remote item's path/name in place without copying and refreshes the cache.", json!({
            "type": "object",
            "properties": {
                "item_id": { "type": "string", "description": "Target file or folder item ID (alternative to path)" },
                "path": { "type": "string", "description": "Drive-relative item path such as /Docs/old.docx (alternative to item_id)" },
                "new_name": { "type": "string", "description": "New file or folder name (omit to keep current name)" },
                "new_parent_id": { "type": "string", "description": "Folder item ID, or a path starting with / such as /Team Docs" },
                "drive": { "type": "string", "description": "Drive ID, library name, or \"me\" for Personal OneDrive" },
                "site": { "type": "string", "description": "SharePoint site ID, name, or URL to resolve drive" }
            }
        })),
        tool_def("delete_item", "Delete a OneDrive or SharePoint file or folder (moves to recycle bin on remote drive and purges local cache). Requires confirm: true.", json!({
            "type": "object",
            "required": ["confirm"],
            "properties": {
                "item_id": { "type": "string", "description": "Target file or folder item ID (alternative to path)" },
                "path": { "type": "string", "description": "Drive-relative item path to delete (alternative to item_id)" },
                "drive": { "type": "string", "description": "Drive ID, library name, or \"me\" for Personal OneDrive" },
                "site": { "type": "string", "description": "SharePoint site ID, name, or URL to resolve drive" },
                "confirm": { "type": "boolean", "description": "Safety guard: must be true to execute deletion" }
            }
        })),
        tool_def("search_files", "Search files in local SQLite FTS5 cache and/or Microsoft Graph. With remote (the default) this costs one Graph search request, at most 100 hits across sites; remote: false searches only the local cache, with no request.", json!({
            "type": "object",
            "required": ["query"],
            "properties": {
                "query": { "type": "string", "description": "Search query keywords or filename terms" },
                "drive": { "type": "string", "description": "Optional drive ID or name to restrict search scope" },
                "site": { "type": "string", "description": "Optional SharePoint site ID, name, or URL to restrict search" },
                "remote": { "type": "boolean", "description": "Default true: query Microsoft Graph and fill remaining slots from the local cache. false searches the local cache only." },
                "limit": { "type": "integer", "description": "Maximum matching items to return (default 30)" }
            }
        })),
        tool_def("create_share_link", "Create a SharePoint/OneDrive sharing link with access type (\"view\", \"edit\", or \"embed\"). Grants remote access: defaults to scope \"organization\" (tenant-only); \"anonymous\" creates a public anyone-with-link URL.", json!({
            "type": "object",
            "properties": {
                "item_id": { "type": "string", "description": "Target file or folder item ID (alternative to path)" },
                "path": { "type": "string", "description": "Drive-relative item path to share (alternative to item_id)" },
                "drive": { "type": "string", "description": "Drive ID, library name, or \"me\" for Personal OneDrive" },
                "site": { "type": "string", "description": "SharePoint site ID, name, or URL to resolve drive" },
                "type": { "type": "string", "enum": ["view", "edit", "embed"], "description": "Link permission type: \"view\" (default), \"edit\", or \"embed\"" },
                "scope": { "type": "string", "enum": ["organization", "anonymous"], "description": "Link audience: \"organization\" (default, tenant-only) or \"anonymous\" (public link)" },
                "expires": { "type": "string", "description": "Optional ISO-8601 UTC expiry timestamp (e.g. 2026-12-31T23:59:59Z)" }
            }
        })),
        tool_def("list_recent", "List recently accessed OneDrive files. One Graph request per 200 items; offline: true reads the cache.", json!({
            "type": "object",
            "properties": {
                "limit": { "type": "integer", "description": "Maximum recent files to return (default 30)" },
                "offline": { "type": "boolean", "description": "Read local SQLite cache only without Graph requests" }
            }
        })),
        tool_def("list_shared_with_me", "List files shared with the signed-in user. One Graph request per 200 items; offline: true reads the cache.", json!({
            "type": "object",
            "properties": {
                "limit": { "type": "integer", "description": "Maximum shared files to return (default 30)" },
                "offline": { "type": "boolean", "description": "Read local SQLite cache only without Graph requests" }
            }
        })),
        tool_def("list_versions", "List version history for a OneDrive or SharePoint file. Without limit this pages through the full history; set limit for a quick look.", json!({
            "type": "object",
            "properties": {
                "item_id": { "type": "string", "description": "Target file item ID (alternative to path)" },
                "path": { "type": "string", "description": "Drive-relative file path (alternative to item_id)" },
                "drive": { "type": "string", "description": "Drive ID, library name, or \"me\" for Personal OneDrive" },
                "site": { "type": "string", "description": "SharePoint site ID, name, or URL to resolve drive" },
                "limit": { "type": "integer", "minimum": 0, "description": "Maximum versions to fetch. Omit to read the full history. has_more reports whether older versions remain." }
            }
        })),
        tool_def("list_lists", "List SharePoint Lists in a site to discover list_id values. Workflow: list_sites -> list_lists -> list_columns -> list_items/update_list_item_field.", json!({
            "type": "object", "required": ["site_id"], "properties": {
                "site_id": { "type": "string", "description": "SharePoint site ID from list_sites" }
            }
        })),
        tool_def("list_items", "Read one page of rows and field values from a SharePoint List (one Graph request per page). Get site_id via list_sites, list_id via list_lists, and internal column names via list_columns.", json!({
            "type": "object", "required": ["site_id", "list_id"], "properties": {
                "site_id": { "type": "string", "description": "SharePoint site ID from list_sites" },
                "list_id": { "type": "string", "description": "SharePoint list ID from list_lists" },
                "fields": { "type": "array", "items": { "type": "string" }, "description": "Internal column names to select" },
                "limit": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Rows in the first page (default 50)" },
                "cursor": { "type": "string", "description": "Opaque next_cursor from the previous page. Pass the same site_id, list_id and fields; do not pass limit." }
            }
        })),
        tool_def("list_columns", "Discover internal column names and types for a SharePoint List (from list_sites -> list_lists) before calling list_items or update_list_item_field.", json!({
            "type": "object", "required": ["site_id", "list_id"], "properties": {
                "site_id": { "type": "string", "description": "SharePoint site ID from list_sites" },
                "list_id": { "type": "string", "description": "SharePoint list ID from list_lists" }
            }
        })),
        tool_def("update_list_item_field", "Write one SharePoint List item field remotely by internal column name and optional row ETag. Discover site_id via list_sites, list_id via list_lists, field via list_columns, and item_id via list_items.", json!({
            "type": "object", "required": ["site_id", "list_id", "item_id", "field", "value"], "properties": {
                "site_id": { "type": "string", "description": "SharePoint site ID from list_sites" },
                "list_id": { "type": "string", "description": "SharePoint list ID from list_lists" },
                "item_id": { "type": "string", "description": "SharePoint list item ID from list_items" },
                "field": { "type": "string", "description": "Exact internal column name from list_columns" },
                "value": { "description": "Typed JSON value, including false, zero, or null where the column permits it" },
                "if_match": { "type": "string", "description": "Apply only if this row ETag is current" }
            }
        })),
    ]
}

fn tool_def(name: &str, description: &str, input_schema: Value) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": input_schema,
    })
}
