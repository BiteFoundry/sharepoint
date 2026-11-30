//! Static MCP tool catalog (20 SharePoint & OneDrive tools) powered by [`bitefoundry_mcp`].

use bitefoundry_mcp::{McpToolDef, ToolAnnotations};
use serde_json::{json, Value};

fn read_tool(
    name: &str,
    title: &str,
    open_world: bool,
    description: &str,
    input_schema: Value,
) -> McpToolDef {
    McpToolDef::new(
        name,
        description,
        input_schema,
        ToolAnnotations::read_only()
            .with_title(title)
            .with_idempotent(true)
            .with_open_world(open_world),
    )
}

fn write_tool(
    name: &str,
    title: &str,
    idempotent: bool,
    description: &str,
    input_schema: Value,
) -> McpToolDef {
    McpToolDef::new(
        name,
        description,
        input_schema,
        ToolAnnotations::write()
            .with_title(title)
            .with_idempotent(idempotent)
            .with_open_world(true),
    )
}

pub(super) fn tool_defs() -> Vec<McpToolDef> {
    let mut defs = Vec::with_capacity(20);
    defs.extend(site_and_drive_tools());
    defs.extend(file_read_tools());
    defs.extend(file_write_tools());
    defs.extend(file_discovery_and_history_tools());
    defs.extend(sharepoint_list_tools());
    defs
}

fn site_and_drive_tools() -> Vec<McpToolDef> {
    vec![
        read_tool(
            "whoami",
            "Show Account Identity",
            false,
            "Show current Microsoft 365 user identity, active persona, and OAuth JWT scope diagnostics from local auth state (no Graph request). Call first to verify authentication and scopes before running remote tools. Returns { authenticated, persona, auth_source, user_id, display_name, email, auth_mode, scope_diagnostics }.",
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        ),
        read_tool(
            "list_sites",
            "List SharePoint Sites",
            true,
            "List followed and discovered SharePoint sites to obtain site IDs for list_drives or list_lists. Makes 1-2 Graph requests (followed sites, then site search) and updates the local SQLite cache; pass offline: true to read cache only without Graph requests. Returns { sites }.",
            json!({
                "type": "object",
                "properties": {
                    "search": { "type": "string", "description": "Filter sites by name or keyword substring" },
                    "limit": { "type": "integer", "description": "Maximum sites to return (default 50)" },
                    "offline": { "type": "boolean", "description": "Read local SQLite cache only without Graph requests" }
                },
                "additionalProperties": false
            }),
        ),
        read_tool(
            "list_drives",
            "List Document Libraries and Drives",
            true,
            "List Personal OneDrive and SharePoint document libraries to obtain drive IDs for file tools. Without site, scans up to 200 sites (one Graph request per site), which can take seconds; pass site from list_sites, or offline: true to read the local cache. Returns { drives, returned, sites_scanned, sites_failed, has_more }.",
            json!({
                "type": "object",
                "properties": {
                    "site": { "type": "string", "description": "Site ID, display name, or URL to scope drive discovery" },
                    "offline": { "type": "boolean", "description": "Read local SQLite cache only without Graph requests" }
                },
                "additionalProperties": false
            }),
        ),
    ]
}

fn file_read_tools() -> Vec<McpToolDef> {
    vec![
        read_tool(
            "list_files",
            "List Drive Files and Folders",
            true,
            "List files and folders inside a OneDrive or SharePoint drive (get drive/site IDs via list_drives or list_sites; pass \"me\" for Personal OneDrive). Costs one Graph request per 200 items and refreshes cache; offline: true reads local SQLite cache only. Returns { drive, items, returned, has_more, source }.",
            json!({
                "type": "object",
                "properties": {
                    "drive": { "type": "string", "description": "Drive ID, library name, or \"me\" for Personal OneDrive" },
                    "site": { "type": "string", "description": "SharePoint site ID, name, or URL to resolve drive" },
                    "parent_id": { "type": "string", "description": "Folder item ID to list (omit for drive root)" },
                    "path": { "type": "string", "description": "Drive-relative folder path such as /Docs (alternative to parent_id)" },
                    "limit": { "type": "integer", "description": "Maximum items (default 100). has_more reports whether the folder holds more." },
                    "offline": { "type": "boolean", "description": "Read local SQLite cache only without Graph requests" },
                    "compact": { "type": "boolean", "description": "Return the drive ID and core item fields" }
                },
                "additionalProperties": false
            }),
        ),
        read_tool(
            "get_file_info",
            "Get File or Folder Metadata",
            true,
            "Get metadata for a file or folder by item_id or path (find IDs via list_files or search_files). Queries Graph and updates cache unless offline: true. Defaults to compact: true (omits custom library columns listed in omitted.list_item_fields); pass fields: [...] or compact: false for full detail. Returns { item }.",
            json!({
                "type": "object",
                "properties": {
                    "item_id": { "type": "string", "description": "Target file or folder item ID (alternative to path)" },
                    "path": { "type": "string", "description": "Drive-relative item path such as /Docs/report.pdf (alternative to item_id)" },
                    "drive": { "type": "string", "description": "Drive ID, library name, or \"me\" for Personal OneDrive" },
                    "site": { "type": "string", "description": "SharePoint site ID, name, or URL to resolve drive" },
                    "offline": { "type": "boolean", "description": "Read local SQLite cache only without Graph requests" },
                    "compact": { "type": "boolean", "description": "Default true: core item fields, eTag, omitted field names and a hint. Pass false for every field, or pass fields: [...] to select specific fields or custom library columns." },
                    "fields": { "type": "array", "items": { "type": "string" }, "description": "Selective field projection matching standard DriveItem fields (description, hashes, created_by, web_url, list_item_fields, etc.) and case-insensitive custom SharePoint document library column names." }
                },
                "additionalProperties": false
            }),
        ),
        read_tool(
            "read_text_file",
            "Read Text File",
            true,
            "Read a UTF-8 or BOM-marked UTF-16 text file inline from Graph (use download_file for binary files; get item_id/path via list_files). Downloads at most max_bytes (default 256 KiB) with no local disk write. Returns { ok, id, drive_id, name, mime_type, e_tag, c_tag, size_bytes, content }.",
            json!({
                "type": "object",
                "properties": {
                    "item_id": { "type": "string", "description": "Target file item ID (alternative to path)" },
                    "path": { "type": "string", "description": "Drive-relative file path such as /Docs/notes.md (alternative to item_id)" },
                    "drive": { "type": "string", "description": "Drive ID, library name, or \"me\" for Personal OneDrive" },
                    "site": { "type": "string", "description": "SharePoint site ID, name, or URL to resolve drive" },
                    "max_bytes": { "type": "integer", "description": "Maximum bytes to download and decode (default 262144)" }
                },
                "additionalProperties": false
            }),
        ),
    ]
}

fn file_write_tools() -> Vec<McpToolDef> {
    vec![
        write_tool(
            "download_file",
            "Download File to Disk",
            true,
            "Download a OneDrive or SharePoint file to local disk (get item_id/path via list_files; use read_text_file for small UTF-8 text). Transfers the whole file, writes to dir, and records a local ETag baseline for safe re-uploads. Returns { ok, path, file_name, mime_type, size_bytes, is_image, drive_id, item_id, e_tag, c_tag }.",
            json!({
                "type": "object",
                "properties": {
                    "item_id": { "type": "string", "description": "Target file item ID (alternative to path)" },
                    "path": { "type": "string", "description": "Drive-relative file path such as /Docs/deck.pptx (alternative to item_id)" },
                    "drive": { "type": "string", "description": "Drive ID, library name, or \"me\" for Personal OneDrive" },
                    "site": { "type": "string", "description": "SharePoint site ID, name, or URL to resolve drive" },
                    "dir": { "type": "string", "description": "Local destination directory path (uses configured download directory if omitted)" }
                },
                "additionalProperties": false
            }),
        ),
        write_tool(
            "upload_file",
            "Upload File",
            false,
            "Upload a local file, base64 bytes, or UTF-8 text to OneDrive/SharePoint (get drive/parent_id via list_drives/list_files). Writes remotely and updates cache; pass if_match (eTag from get_file_info) for ETag-safe replacement. Files >= 4 MiB or conditional replacements use ~3 MiB chunked sessions. Returns { item }.",
            json!({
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
                },
                "additionalProperties": false
            }),
        ),
        write_tool(
            "create_folder",
            "Create Folder",
            false,
            "Create a new folder in OneDrive or a SharePoint document library (discover drive/site via list_drives and parent_id via list_files; omit parent_id for drive root). Writes remotely via Graph and updates the local SQLite cache. Returns { item }.",
            json!({
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string", "description": "New folder name to create inside parent_id or drive root" },
                    "drive": { "type": "string", "description": "Drive ID, library name, or \"me\" for Personal OneDrive" },
                    "site": { "type": "string", "description": "SharePoint site ID, name, or URL to resolve drive" },
                    "parent_id": { "type": "string", "description": "Folder item ID, or a path starting with / such as /Team Docs" }
                },
                "additionalProperties": false
            }),
        ),
        write_tool(
            "move_or_rename_item",
            "Move or Rename Item",
            true,
            "Rename and/or move a OneDrive or SharePoint file or folder in place without copying (find item_id/path via list_files and target folder via list_files). Updates the remote item via Graph and refreshes the local SQLite cache. Returns { item }.",
            json!({
                "type": "object",
                "properties": {
                    "item_id": { "type": "string", "description": "Target file or folder item ID (alternative to path)" },
                    "path": { "type": "string", "description": "Drive-relative item path such as /Docs/old.docx (alternative to item_id)" },
                    "new_name": { "type": "string", "description": "New file or folder name (omit to keep current name)" },
                    "new_parent_id": { "type": "string", "description": "Folder item ID, or a path starting with / such as /Team Docs" },
                    "drive": { "type": "string", "description": "Drive ID, library name, or \"me\" for Personal OneDrive" },
                    "site": { "type": "string", "description": "SharePoint site ID, name, or URL to resolve drive" }
                },
                "additionalProperties": false
            }),
        ),
        McpToolDef::new(
            "delete_item",
            "Delete a OneDrive or SharePoint file or folder (find item_id/path via list_files). Destructive remote action: moves the item to the remote recycle bin and purges the local SQLite cache. Requires literal confirm: true or the call fails before contacting Graph. Returns { ok, deleted, drive_id, item_id, name }.",
            json!({
                "type": "object",
                "required": ["confirm"],
                "properties": {
                    "item_id": { "type": "string", "description": "Target file or folder item ID (alternative to path)" },
                    "path": { "type": "string", "description": "Drive-relative item path to delete (alternative to item_id)" },
                    "drive": { "type": "string", "description": "Drive ID, library name, or \"me\" for Personal OneDrive" },
                    "site": { "type": "string", "description": "SharePoint site ID, name, or URL to resolve drive" },
                    "confirm": { "type": "boolean", "description": "Safety guard: must be true to execute deletion" }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::destructive()
                .with_title("Delete File or Folder")
                .with_idempotent(true)
                .with_open_world(true),
        )
        .with_requires_confirm(true),
    ]
}

fn file_discovery_and_history_tools() -> Vec<McpToolDef> {
    vec![
        read_tool(
            "search_files",
            "Search Files",
            true,
            "Search files in local SQLite FTS5 cache and/or Microsoft Graph (optionally scope with drive/site from list_drives/list_sites). Default remote: true makes one Graph search request (up to 100 hits) plus cache fill; remote: false searches only the local cache with no request. Returns { query, items }.",
            json!({
                "type": "object",
                "required": ["query"],
                "properties": {
                    "query": { "type": "string", "description": "Search query keywords or filename terms" },
                    "drive": { "type": "string", "description": "Optional drive ID or name to restrict search scope" },
                    "site": { "type": "string", "description": "Optional SharePoint site ID, name, or URL to restrict search" },
                    "remote": { "type": "boolean", "description": "Default true: query Microsoft Graph and fill remaining slots from the local cache. false searches the local cache only." },
                    "limit": { "type": "integer", "description": "Maximum matching items to return (default 30)" }
                },
                "additionalProperties": false
            }),
        ),
        write_tool(
            "create_share_link",
            "Create Sharing Link",
            false,
            "Create a SharePoint or OneDrive sharing link (\"view\", \"edit\", or \"embed\") for an item from list_files. External side effect granting remote access: defaults to scope \"organization\" (tenant-only); \"anonymous\" creates a public link. Writes to Graph with no local cache mutation. Returns { link }.",
            json!({
                "type": "object",
                "properties": {
                    "item_id": { "type": "string", "description": "Target file or folder item ID (alternative to path)" },
                    "path": { "type": "string", "description": "Drive-relative item path to share (alternative to item_id)" },
                    "drive": { "type": "string", "description": "Drive ID, library name, or \"me\" for Personal OneDrive" },
                    "site": { "type": "string", "description": "SharePoint site ID, name, or URL to resolve drive" },
                    "type": { "type": "string", "enum": ["view", "edit", "embed"], "description": "Link permission type: \"view\" (default), \"edit\", or \"embed\"" },
                    "scope": { "type": "string", "enum": ["organization", "anonymous"], "description": "Link audience: \"organization\" (default, tenant-only) or \"anonymous\" (public link)" },
                    "expires": { "type": "string", "description": "Optional ISO-8601 UTC expiry timestamp (e.g. 2026-12-31T23:59:59Z)" }
                },
                "additionalProperties": false
            }),
        ),
        read_tool(
            "list_recent",
            "List Recent Files",
            true,
            "List recently accessed OneDrive files for the signed-in user (use list_files to browse a specific library). Costs one Graph request per 200 items and refreshes the local cache; pass offline: true to read local SQLite cache only with no Graph request. Returns { items }.",
            json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "description": "Maximum recent files to return (default 30)" },
                    "offline": { "type": "boolean", "description": "Read local SQLite cache only without Graph requests" }
                },
                "additionalProperties": false
            }),
        ),
        read_tool(
            "list_shared_with_me",
            "List Files Shared With Me",
            true,
            "List files and folders shared with the signed-in user (use list_files for items inside a known drive). Costs one Graph request per 200 items and refreshes the local cache; pass offline: true to read local SQLite cache only with no Graph request. Returns { items }.",
            json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "description": "Maximum shared files to return (default 30)" },
                    "offline": { "type": "boolean", "description": "Read local SQLite cache only without Graph requests" }
                },
                "additionalProperties": false
            }),
        ),
        read_tool(
            "list_versions",
            "List File Versions",
            true,
            "List version history for a OneDrive or SharePoint file (get item_id/path via list_files). Queries Graph live (never cached); without limit this pages through the full history, so pass limit for a quick look. Returns { item_id, drive_id, versions, returned, has_more }.",
            json!({
                "type": "object",
                "properties": {
                    "item_id": { "type": "string", "description": "Target file item ID (alternative to path)" },
                    "path": { "type": "string", "description": "Drive-relative file path (alternative to item_id)" },
                    "drive": { "type": "string", "description": "Drive ID, library name, or \"me\" for Personal OneDrive" },
                    "site": { "type": "string", "description": "SharePoint site ID, name, or URL to resolve drive" },
                    "limit": { "type": "integer", "minimum": 0, "description": "Maximum versions to fetch. Omit to read the full history. has_more reports whether older versions remain." }
                },
                "additionalProperties": false
            }),
        ),
    ]
}

fn sharepoint_list_tools() -> Vec<McpToolDef> {
    vec![
        read_tool(
            "list_lists",
            "List SharePoint Lists",
            true,
            "List SharePoint Lists in a site via Graph to discover list_id values (live query, not cached). Get site_id from list_sites first; then call list_columns before list_items or update_list_item_field. Returns { lists, returned }.",
            json!({
                "type": "object",
                "required": ["site_id"],
                "properties": {
                    "site_id": { "type": "string", "description": "SharePoint site ID from list_sites" }
                },
                "additionalProperties": false
            }),
        ),
        read_tool(
            "list_items",
            "List SharePoint List Items",
            true,
            "Read one page of rows and field values from a SharePoint List (one live Graph request per page, not cached). Get site_id via list_sites, list_id via list_lists, and internal column names via list_columns. Returns { items, returned, has_more, next_cursor }.",
            json!({
                "type": "object",
                "required": ["site_id", "list_id"],
                "properties": {
                    "site_id": { "type": "string", "description": "SharePoint site ID from list_sites" },
                    "list_id": { "type": "string", "description": "SharePoint list ID from list_lists" },
                    "fields": { "type": "array", "items": { "type": "string" }, "description": "Internal column names to select" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Rows in the first page (default 50)" },
                    "cursor": { "type": "string", "description": "Opaque next_cursor from the previous page. Pass the same site_id, list_id and fields; do not pass limit." }
                },
                "additionalProperties": false
            }),
        ),
        read_tool(
            "list_columns",
            "List SharePoint List Columns",
            true,
            "Discover internal column names, types, and read-only flags for a SharePoint List via Graph (cached in memory for field validation). Get site_id from list_sites and list_id from list_lists before calling list_items or update_list_item_field. Returns { columns }.",
            json!({
                "type": "object",
                "required": ["site_id", "list_id"],
                "properties": {
                    "site_id": { "type": "string", "description": "SharePoint site ID from list_sites" },
                    "list_id": { "type": "string", "description": "SharePoint list ID from list_lists" }
                },
                "additionalProperties": false
            }),
        ),
        write_tool(
            "update_list_item_field",
            "Update SharePoint List Item Field",
            true,
            "Write one SharePoint List item field remotely via Graph PATCH by internal column name. Get site_id via list_sites, list_id via list_lists, field via list_columns, and item_id/e_tag via list_items; pass if_match for ETag-safe optimistic concurrency. Returns { item_id, field, e_tag, fields }.",
            json!({
                "type": "object",
                "required": ["site_id", "list_id", "item_id", "field", "value"],
                "properties": {
                    "site_id": { "type": "string", "description": "SharePoint site ID from list_sites" },
                    "list_id": { "type": "string", "description": "SharePoint list ID from list_lists" },
                    "item_id": { "type": "string", "description": "SharePoint list item ID from list_items" },
                    "field": { "type": "string", "description": "Exact internal column name from list_columns" },
                    "value": { "description": "Typed JSON value, including false, zero, or null where the column permits it" },
                    "if_match": { "type": "string", "description": "Apply only if this row ETag is current" }
                },
                "additionalProperties": false
            }),
        ),
    ]
}

pub fn tool_catalog() -> Vec<Value> {
    bitefoundry_mcp::tool_catalog(&tool_defs(), false)
}
