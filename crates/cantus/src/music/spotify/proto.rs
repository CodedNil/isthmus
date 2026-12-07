//! The fields Cantus uses of Spotify's protobuf messages. Tags and enum values are Spotify's; keep them when editing.
#![allow(clippy::derive_partial_eq_without_eq, reason = "some messages hold floats")]
use std::collections::HashMap;

/// Declares messages as `field: Type = tag (kind)`, where the kind is the rest of the field's `prost` attribute.
macro_rules! messages {
    ($($(#[$doc:meta])* $name:ident {
        $($(#[$field_doc:meta])* $field:ident: $type:ty = $tag:literal ($($kind:tt)+)),* $(,)?
    })+) => {$(
        $(#[$doc])*
        #[derive(Clone, PartialEq, prost::Message)]
        pub struct $name {
            $($(#[$field_doc])* #[prost($($kind)+, tag = $tag)] pub $field: $type,)*
        }
    )+};
}

// Spotify Connect: registering as an observer, and the state it then pushes.
messages! {
    ClusterUpdate { cluster: Option<Cluster> = 1 (message, optional) }
    Cluster {
        active_device_id: String = 2 (string),
        player_state: Option<PlayerState> = 3 (message, optional),
        server_timestamp_ms: i64 = 9 (int64),
    }
    PutStateRequest {
        device: Option<Device> = 2 (message, optional),
        member_type: i32 = 3 (int32),
        put_state_reason: i32 = 5 (enumeration = "PutStateReason"),
        client_side_timestamp: u64 = 12 (uint64),
    }
    Device {
        device_info: Option<DeviceInfo> = 1 (message, optional),
        player_state: Option<PlayerState> = 2 (message, optional),
    }
    DeviceInfo {
        name: String = 3 (string),
        capabilities: Option<Capabilities> = 4 (message, optional),
        device_type: i32 = 7 (int32),
        device_id: String = 10 (string),
        client_id: String = 13 (string),
    }
    Capabilities {
        is_observable: bool = 7 (bool),
        supported_types: Vec<String> = 9 (string, repeated),
        hidden: bool = 12 (bool),
        supports_playlist_v2: bool = 15 (bool),
        needs_full_player_state: bool = 22 (bool),
        supports_gzip_pushes: bool = 23 (bool),
    }
    PlayerState {
        /// Server time of this state in milliseconds.
        timestamp: i64 = 1 (int64),
        context_uri: String = 2 (string),
        track: Option<ProvidedTrack> = 7 (message, optional),
        playback_speed: f64 = 9 (double),
        /// Track position in milliseconds at `timestamp`.
        position_as_of_timestamp: i64 = 10 (int64),
        duration: i64 = 11 (int64),
        is_playing: bool = 12 (bool),
        is_paused: bool = 13 (bool),
        is_buffering: bool = 14 (bool),
        options: Option<()> = 16 (message, optional),
        suppressions: Option<()> = 18 (message, optional),
        prev_tracks: Vec<ProvidedTrack> = 19 (message, repeated),
        next_tracks: Vec<ProvidedTrack> = 20 (message, repeated),
        session_id: String = 23 (string),
    }
    /// One occurrence in the queue, which `uid` tells apart from repeats of the same track.
    ProvidedTrack {
        uri: String = 1 (string),
        uid: String = 2 (string),
        metadata: HashMap<String, String> = 3 (map = "string, string"),
    }
}

impl PutStateRequest {
    pub const CONNECT_STATE_MEMBER: i32 = 2;
}

impl DeviceInfo {
    pub const OBSERVER: i32 = 102;
}

#[derive(Debug, prost::Enumeration)]
pub enum PutStateReason {
    Unknown = 0,
    NewDevice = 3,
    NewConnection = 9,
}

// `GetLists`: reading playlists and the root list that holds them.
messages! {
    GetListsRequest { requests: Vec<GetListRequest> = 1 (message, repeated) }
    GetListRequest {
        identifier: Option<ListIdentifier> = 1 (message, optional),
        options: Option<RequestOptions> = 2 (message, optional),
    }
    ListIdentifier { uri: String = 1 (string) }
    RequestOptions { requested_fields: Option<RequestedFields> = 4 (message, optional) }
    RequestedFields { list_response: Option<ListResponseRequestedFields> = 2 (message, optional) }
    ListResponseRequestedFields { entity: Option<ListEntityRequestedFields> = 1 (message, optional) }
    ListEntityRequestedFields {
        attributes: Option<AttributesRequestedFields> = 1 (message, optional),
        items: Option<ItemRequestedFields> = 2 (message, optional),
        meta_items: Option<MetaItemsRequestedFields> = 3 (message, optional),
    }
    ItemRequestedFields { attributes: Option<AttributesRequestedFields> = 2 (message, optional) }
    MetaItemsRequestedFields { attributes: Option<AttributesRequestedFields> = 1 (message, optional) }
    AttributesRequestedFields { requested_field: Vec<i32> = 1 (enumeration = "AttributeKind", repeated) }
    /// Results in the order they were requested.
    GetListsResponse { responses: Vec<GetListResponse> = 1 (message, repeated) }
    GetListResponse {
        entity: Option<ListEntity> = 1 (message, optional),
        info: Option<ResponseInfo> = 2 (message, optional),
    }
    ListEntity {
        attributes: Option<Attributes> = 1 (message, optional),
        items: Vec<ListItem> = 2 (message, repeated),
        /// The lists a root list refers to, by URI.
        meta_items: HashMap<String, MetaItem> = 3 (map = "string, message"),
    }
    ListItem { attributes: Option<Attributes> = 2 (message, optional) }
    MetaItem {
        attributes: Option<Attributes> = 1 (message, optional),
        info: Option<ResponseInfo> = 2 (message, optional),
    }
    Attributes {
        uri: String = 1 (string),
        name: String = 3 (string),
        picture_file_id: Vec<u8> = 20 (bytes),
        picture_sizes: Option<PictureSizes> = 21 (message, optional),
    }
    PictureSizes { picture_size: Vec<PictureSize> = 1 (message, repeated) }
    PictureSize { url: String = 2 (string) }
    ResponseInfo {
        request_error: Option<RequestError> = 1 (message, optional),
        revision: Vec<u8> = 7 (bytes),
    }
    RequestError { message: String = 6 (string) }
}

#[derive(Debug, prost::Enumeration)]
pub enum AttributeKind {
    Unspecified = 0,
    Uri = 1,
    Name = 3,
    PictureFileId = 20,
    PictureSizes = 21,
}

// Editing playlists and saved tracks, and notices that they changed.
messages! {
    ListChanges {
        base_revision: Option<Vec<u8>> = 1 (bytes, optional),
        deltas: Vec<Delta> = 2 (message, repeated),
    }
    Delta { base_version: Option<Vec<u8>> = 1 (bytes, optional), ops: Vec<Operation> = 2 (message, repeated) }
    Operation {
        kind: i32 = 1 (enumeration = "OperationKind", required),
        add: Option<Add> = 2 (message, optional),
        remove: Option<Remove> = 3 (message, optional),
    }
    Add { items: Vec<Item> = 2 (message, repeated), add_last: Option<bool> = 4 (bool, optional) }
    Remove { items: Vec<Item> = 3 (message, repeated), items_as_key: Option<bool> = 7 (bool, optional) }
    Item { uri: String = 1 (string, required) }
    PlaylistNotification {
        /// Playlist URI, or the new revision in a root-list notification.
        uri_or_revision: Vec<u8> = 1 (bytes),
        /// Playlist revision, or the parent revision in a root-list notification.
        revision_or_parent: Vec<u8> = 2 (bytes),
        ops: Vec<NotificationOperation> = 4 (message, repeated),
    }
    NotificationOperation { kind: i32 = 1 (enumeration = "OperationKind") }
    WriteRequest {
        username: String = 1 (string),
        set: String = 2 (string),
        items: Vec<CollectionItem> = 3 (message, repeated),
    }
    CollectionItem { uri: String = 1 (string), added_at: i64 = 2 (int64), is_removed: bool = 3 (bool) }
}

#[derive(Debug, prost::Enumeration)]
pub enum OperationKind {
    Unknown = 0,
    Add = 2,
    Remove = 3,
}

// Extended metadata: catalog details for a batch of tracks.
messages! {
    BatchedEntityRequest { entity_request: Vec<EntityRequest> = 2 (message, repeated) }
    EntityRequest { entity_uri: String = 1 (string), query: Vec<ExtensionQuery> = 2 (message, repeated) }
    ExtensionQuery { extension_kind: i32 = 1 (enumeration = "ExtensionKind") }
    BatchedExtensionResponse { extended_metadata: Vec<EntityExtensionDataArray> = 2 (message, repeated) }
    EntityExtensionDataArray {
        extension_kind: i32 = 2 (enumeration = "ExtensionKind"),
        extension_data: Vec<EntityExtensionData> = 3 (message, repeated),
    }
    EntityExtensionData {
        header: Option<EntityExtensionDataHeader> = 1 (message, optional),
        entity_uri: String = 2 (string),
        extension_data: Option<prost_types::Any> = 3 (message, optional),
    }
    EntityExtensionDataHeader { status_code: i32 = 1 (int32) }
    CatalogTrack {
        name: Option<String> = 2 (string, optional),
        album: Option<Album> = 3 (message, optional),
        artist: Vec<Artist> = 4 (message, repeated),
        duration: Option<i32> = 7 (sint32, optional),
        external_id: Vec<ExternalId> = 10 (message, repeated),
        original_title: Option<String> = 27 (string, optional),
    }
    Artist { name: Option<String> = 2 (string, optional) }
    Album { name: Option<String> = 2 (string, optional), cover_group: Option<ImageGroup> = 17 (message, optional) }
    ImageGroup { image: Vec<Image> = 1 (message, repeated) }
    Image { file_id: Option<Vec<u8>> = 1 (bytes, optional), width: Option<i32> = 3 (sint32, optional) }
    /// A scheme and value, such as an ISRC.
    ExternalId { r#type: Option<String> = 1 (string, optional), id: Option<String> = 2 (string, optional) }
}

#[derive(Debug, prost::Enumeration)]
pub enum ExtensionKind {
    Unknown = 0,
    TrackV4 = 10,
}

// The v3 lyrics response.
messages! {
    SpotifyLyrics { lyrics: Option<Sheet> = 1 (message, optional) }
    Sheet { sync_type: i32 = 1 (int32), lines: Vec<Line> = 2 (message, repeated) }
    Line {
        start_time_ms: i64 = 1 (int64),
        end_time_ms: i64 = 2 (int64),
        words: String = 3 (string),
        sync_data: Vec<SyncData> = 4 (message, repeated),
    }
    SyncData { start_time_ms: i64 = 1 (int64), end_time_ms: i64 = 2 (int64), num_chars: i64 = 3 (int64) }
}
