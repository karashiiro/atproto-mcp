use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use fluent_uri::Uri;
use jacquard::CowStr;
use jacquard::xrpc::XrpcExt;
use rmcp::{
    ServerHandler,
    handler::server::{tool::ToolRouter, wrapper::Parameters},
    model::{Content, Implementation, ServerCapabilities, ServerInfo},
    tool,
};
use schemars;
use serde::Deserialize;

/// AppView base URL — serves app.bsky.* search queries without auth.
const APPVIEW_BASE: &str = "https://public.api.bsky.app";

/// Identity resolver — resolves handles/DIDs to their PDS endpoint.
const IDENTITY_RESOLVER_BASE: &str = "https://slingshot.microcosm.blue";

const SERVER_INSTRUCTIONS: &str = "\
AT Protocol data reader. Provides tools for reading and searching public data \
on the AT Protocol network without authentication. Operates at the repo, \
collection, and record level — resolve identities, browse any repository's \
collections, fetch individual records, and read blobs. The PDS for each \
repository is resolved dynamically from the identity layer, so this works \
with any AT Protocol PDS, not just Bluesky. Also supports Bluesky search \
for posts and actors via the AppView.";

// ---------------------------------------------------------------------------
// Identity resolution types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
struct MiniDoc {
    did: String,
    #[allow(dead_code)]
    handle: String,
    pds: String,
    #[allow(dead_code)]
    signing_key: String,
}

// ---------------------------------------------------------------------------
// Parameter structs
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ResolveHandleParams {
    #[schemars(description = "The AT Protocol handle to resolve (e.g. 'alice.bsky.social')")]
    pub handle: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DescribeRepoParams {
    #[schemars(
        description = "The handle or DID of the repository to describe (e.g. 'alice.bsky.social' or 'did:plc:...')"
    )]
    pub repo: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ListRecordsParams {
    #[schemars(
        description = "The handle or DID of the repository (e.g. 'alice.bsky.social' or 'did:plc:...')"
    )]
    pub repo: String,

    #[schemars(
        description = "The NSID of the collection to list (e.g. 'app.bsky.feed.post', 'app.bsky.actor.profile', 'app.bsky.graph.follow')"
    )]
    pub collection: String,

    #[schemars(description = "Maximum number of records to return (1-100, default 50)")]
    pub limit: Option<i64>,

    #[schemars(description = "Pagination cursor from a previous response")]
    pub cursor: Option<String>,

    #[schemars(description = "If true, return results in reverse chronological order")]
    pub reverse: Option<bool>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetRecordParams {
    #[schemars(
        description = "The handle or DID of the repository (e.g. 'alice.bsky.social' or 'did:plc:...')"
    )]
    pub repo: String,

    #[schemars(
        description = "The NSID of the collection (e.g. 'app.bsky.feed.post', 'app.bsky.actor.profile')"
    )]
    pub collection: String,

    #[schemars(description = "The record key (e.g. 'self' for profile, or a TID like '3lbzmo3wfhc2j')")]
    pub rkey: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetBlobParams {
    #[schemars(
        description = "The handle or DID of the repository that owns the blob (e.g. 'alice.bsky.social' or 'did:plc:...')"
    )]
    pub repo: String,

    #[schemars(description = "The CID (Content Identifier) of the blob to fetch")]
    pub cid: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SearchPostsParams {
    #[schemars(description = "The search query string")]
    pub q: String,

    #[schemars(description = "Maximum number of results to return (1-100, default 25)")]
    pub limit: Option<i64>,

    #[schemars(description = "Pagination cursor from a previous response")]
    pub cursor: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SearchActorsParams {
    #[schemars(description = "The search query string")]
    pub q: String,

    #[schemars(description = "Maximum number of results to return (1-100, default 25)")]
    pub limit: Option<i64>,

    #[schemars(description = "Pagination cursor from a previous response")]
    pub cursor: Option<String>,
}

// ---------------------------------------------------------------------------
// Server
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct AtprotoServer {
    client: reqwest::Client,
    tool_router: ToolRouter<Self>,
}

impl AtprotoServer {
    fn appview_uri(&self) -> Uri<String> {
        Uri::parse(APPVIEW_BASE).unwrap().to_owned()
    }

    /// Resolve an identifier (handle or DID) to its full identity document,
    /// including the PDS endpoint URL and DID.
    async fn resolve_identity(&self, identifier: &str) -> Result<MiniDoc, String> {
        let url = format!(
            "{IDENTITY_RESOLVER_BASE}/xrpc/blue.microcosm.identity.resolveMiniDoc?identifier={identifier}"
        );
        let response = self
            .client
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("Identity resolution request failed: {e}"))?;

        if !response.status().is_success() {
            return Err(format!(
                "Identity resolution failed (HTTP {}): could not resolve '{identifier}'",
                response.status()
            ));
        }

        response
            .json()
            .await
            .map_err(|e| format!("Failed to parse identity response: {e}"))
    }

    /// Resolve an identifier to the URI of its PDS.
    async fn resolve_pds_uri(&self, identifier: &str) -> Result<Uri<String>, String> {
        let doc = self.resolve_identity(identifier).await?;
        Uri::parse(doc.pds).map_err(|e| format!("Invalid PDS URL: {e:?}"))
    }
}

#[rmcp::tool_router]
impl AtprotoServer {
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::new(),
            tool_router: Self::tool_router(),
        }
    }

    #[tool(
        name = "resolve_handle",
        description = "Resolve an AT Protocol handle to its DID (Decentralized Identifier)"
    )]
    async fn resolve_handle(
        &self,
        Parameters(ResolveHandleParams { handle }): Parameters<ResolveHandleParams>,
    ) -> String {
        use jacquard::api::com_atproto::identity::resolve_handle::ResolveHandle;

        let pds = match self.resolve_pds_uri(&handle).await {
            Ok(uri) => uri,
            Err(e) => return e,
        };

        let request = ResolveHandle::new().handle(handle).build();
        match self.client.xrpc(pds).send(&request).await {
            Ok(response) => match response.into_output() {
                Ok(output) => {
                    serde_json::to_string_pretty(&output).unwrap_or_else(|e| format!("Error serializing response: {e}"))
                }
                Err(e) => format!("Error parsing response: {e}"),
            },
            Err(e) => format!("Request failed: {e}"),
        }
    }

    #[tool(
        name = "describe_repo",
        description = "Get metadata about a repository, including its handle, DID, and the collections it contains"
    )]
    async fn describe_repo(
        &self,
        Parameters(DescribeRepoParams { repo }): Parameters<DescribeRepoParams>,
    ) -> String {
        use jacquard::api::com_atproto::repo::describe_repo::DescribeRepo;

        let pds = match self.resolve_pds_uri(&repo).await {
            Ok(uri) => uri,
            Err(e) => return e,
        };

        let request = DescribeRepo::new().repo(repo).build();
        match self.client.xrpc(pds).send(&request).await {
            Ok(response) => match response.into_output() {
                Ok(output) => {
                    serde_json::to_string_pretty(&output).unwrap_or_else(|e| format!("Error serializing response: {e}"))
                }
                Err(e) => format!("Error parsing response: {e}"),
            },
            Err(e) => format!("Request failed: {e}"),
        }
    }

    #[tool(
        name = "list_records",
        description = "List records in a specific collection of a repository. Use describe_repo first to discover available collections"
    )]
    async fn list_records(
        &self,
        Parameters(ListRecordsParams { repo, collection, limit, cursor, reverse }): Parameters<ListRecordsParams>,
    ) -> String {
        use jacquard::api::com_atproto::repo::list_records::ListRecords;

        let pds = match self.resolve_pds_uri(&repo).await {
            Ok(uri) => uri,
            Err(e) => return e,
        };

        let mut builder = ListRecords::new().repo(repo).collection(collection);
        if let Some(limit) = limit {
            builder = builder.limit(limit);
        }
        if let Some(cursor) = cursor {
            builder = builder.cursor(CowStr::from(cursor));
        }
        if let Some(reverse) = reverse {
            builder = builder.reverse(reverse);
        }
        let request = builder.build();

        match self.client.xrpc(pds).send(&request).await {
            Ok(response) => match response.into_output() {
                Ok(output) => {
                    serde_json::to_string_pretty(&output).unwrap_or_else(|e| format!("Error serializing response: {e}"))
                }
                Err(e) => format!("Error parsing response: {e}"),
            },
            Err(e) => format!("Request failed: {e}"),
        }
    }

    #[tool(
        name = "get_record",
        description = "Fetch a single record from a repository by its collection and record key"
    )]
    async fn get_record(
        &self,
        Parameters(GetRecordParams { repo, collection, rkey }): Parameters<GetRecordParams>,
    ) -> String {
        use jacquard::api::com_atproto::repo::get_record::GetRecord;
        use jacquard::types::recordkey::Rkey;

        let pds = match self.resolve_pds_uri(&repo).await {
            Ok(uri) => uri,
            Err(e) => return e,
        };

        let request = GetRecord::new()
            .repo(repo)
            .collection(collection)
            .rkey(Rkey::from(rkey))
            .build();

        match self.client.xrpc(pds).send(&request).await {
            Ok(response) => match response.into_output() {
                Ok(output) => {
                    serde_json::to_string_pretty(&output).unwrap_or_else(|e| format!("Error serializing response: {e}"))
                }
                Err(e) => format!("Error parsing response: {e}"),
            },
            Err(e) => format!("Request failed: {e}"),
        }
    }

    #[tool(
        name = "get_blob",
        description = "Fetch a blob (image, video, etc.) from a repository by its CID. Returns image blobs as inline images and other blob types as base64-encoded data with their content type"
    )]
    async fn get_blob(
        &self,
        Parameters(GetBlobParams { repo, cid }): Parameters<GetBlobParams>,
    ) -> Content {
        let doc = match self.resolve_identity(&repo).await {
            Ok(doc) => doc,
            Err(e) => return Content::text(e),
        };

        let url = format!(
            "{}/xrpc/com.atproto.sync.getBlob?did={}&cid={}",
            doc.pds, doc.did, cid
        );

        let response = match self.client.get(&url).send().await {
            Ok(r) => r,
            Err(e) => return Content::text(format!("Request failed: {e}")),
        };

        if !response.status().is_success() {
            return Content::text(format!(
                "Blob fetch failed (HTTP {})",
                response.status()
            ));
        }

        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_string();

        let bytes = match response.bytes().await {
            Ok(b) => b,
            Err(e) => return Content::text(format!("Failed to read blob body: {e}")),
        };

        let encoded = BASE64.encode(&bytes);

        if content_type.starts_with("image/") {
            Content::image(encoded, &content_type)
        } else {
            Content::text(format!(
                "Blob ({content_type}, {} bytes)\n\nBase64:\n{encoded}",
                bytes.len()
            ))
        }
    }

    #[tool(
        name = "search_posts",
        description = "Search for posts on the AT Protocol network by keyword or phrase"
    )]
    async fn search_posts(
        &self,
        Parameters(SearchPostsParams { q, limit, cursor }): Parameters<SearchPostsParams>,
    ) -> String {
        use jacquard::api::app_bsky::feed::search_posts::SearchPosts;

        let mut builder = SearchPosts::new().q(q);
        if let Some(limit) = limit {
            builder = builder.limit(limit);
        }
        if let Some(cursor) = cursor {
            builder = builder.cursor(CowStr::from(cursor));
        }
        let request = builder.build();

        match self.client.xrpc(self.appview_uri()).send(&request).await {
            Ok(response) => match response.into_output() {
                Ok(output) => {
                    serde_json::to_string_pretty(&output).unwrap_or_else(|e| format!("Error serializing response: {e}"))
                }
                Err(e) => format!("Error parsing response: {e}"),
            },
            Err(e) => format!("Request failed: {e}"),
        }
    }

    #[tool(
        name = "search_actors",
        description = "Search for users on the AT Protocol network by name or handle"
    )]
    async fn search_actors(
        &self,
        Parameters(SearchActorsParams { q, limit, cursor }): Parameters<SearchActorsParams>,
    ) -> String {
        use jacquard::api::app_bsky::actor::search_actors::SearchActors;

        let mut builder = SearchActors::new().q(CowStr::from(q));
        if let Some(limit) = limit {
            builder = builder.limit(limit);
        }
        if let Some(cursor) = cursor {
            builder = builder.cursor(CowStr::from(cursor));
        }
        let request = builder.build();

        match self.client.xrpc(self.appview_uri()).send(&request).await {
            Ok(response) => match response.into_output() {
                Ok(output) => {
                    serde_json::to_string_pretty(&output).unwrap_or_else(|e| format!("Error serializing response: {e}"))
                }
                Err(e) => format!("Error parsing response: {e}"),
            },
            Err(e) => format!("Request failed: {e}"),
        }
    }
}

#[rmcp::tool_handler]
impl ServerHandler for AtprotoServer {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                env!("CARGO_PKG_NAME"),
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(SERVER_INSTRUCTIONS.to_string())
    }
}
