//! Multimodal content parts, flexible user input normalization, and input delivery modes.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// One multimodal content fragment inside a message, user input, or tool output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ContentPart {
    /// Plain UTF-8 text content.
    #[serde(rename_all = "camelCase")]
    Text {
        /// Text payload.
        text: String,
    },
    /// Reference to a local or remote file attachment.
    #[serde(rename_all = "camelCase")]
    File {
        /// Local filesystem path, when referencing a workspace or host file.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        /// External or content-addressed URI.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uri: Option<String>,
        /// IANA media type (for example `"application/pdf"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        media_type: Option<String>,
        /// Display filename.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Inline or URI-referenced image attachment.
    #[serde(rename_all = "camelCase")]
    Image {
        /// Image URI, when referenced rather than embedded inline.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uri: Option<String>,
        /// Base64-encoded image bytes, when embedded inline.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<String>,
        /// IANA media type (for example `"image/png"`).
        media_type: String,
    },
    /// Extensible application-defined content fragment.
    #[serde(rename_all = "camelCase")]
    Custom {
        /// Stable extension content kind identifier.
        kind: String,
        /// Arbitrary JSON payload.
        data: serde_json::Value,
    },
}

impl ContentPart {
    /// Constructs a [`ContentPart::Text`] fragment.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }
}

/// User-supplied multimodal input accepting either a bare JSON string or an array of [`ContentPart`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Input {
    parts: Vec<ContentPart>,
}

impl Input {
    /// Constructs an input from an explicit list of content parts.
    #[must_use]
    pub fn new(parts: Vec<ContentPart>) -> Self {
        Self { parts }
    }

    /// Constructs a single-part plain text input.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            parts: vec![ContentPart::text(text)],
        }
    }

    /// Borrows the normalized content parts.
    #[must_use]
    pub fn parts(&self) -> &[ContentPart] {
        &self.parts
    }

    /// Consumes the input and returns the normalized content parts.
    #[must_use]
    pub fn into_parts(self) -> Vec<ContentPart> {
        self.parts
    }

    /// Returns `true` when there are no parts or every part is whitespace-only text.
    #[must_use]
    pub fn is_blank(&self) -> bool {
        self.parts.iter().all(|part| match part {
            ContentPart::Text { text } => text.trim().is_empty(),
            ContentPart::File { .. } | ContentPart::Image { .. } | ContentPart::Custom { .. } => {
                false
            }
        })
    }

    /// Concatenates all text parts into a single plain string, joining non-empty segments with `\n`.
    #[must_use]
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for part in &self.parts {
            if let ContentPart::Text { text } = part {
                if !out.is_empty() && !text.is_empty() {
                    out.push('\n');
                }
                out.push_str(text);
            }
        }
        out
    }
}

impl From<String> for Input {
    fn from(text: String) -> Self {
        Self::text(text)
    }
}

impl From<&str> for Input {
    fn from(text: &str) -> Self {
        Self::text(text)
    }
}

impl From<Vec<ContentPart>> for Input {
    fn from(parts: Vec<ContentPart>) -> Self {
        Self { parts }
    }
}

impl Serialize for Input {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        self.parts.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Input {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum RawInput {
            Text(String),
            Parts(Vec<ContentPart>),
        }

        match RawInput::deserialize(deserializer)? {
            RawInput::Text(text) => Ok(Self::text(text)),
            RawInput::Parts(parts) => Ok(Self { parts }),
        }
    }
}

#[cfg(feature = "openapi")]
impl utoipa::PartialSchema for Input {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        use utoipa::openapi::schema::{
            ArrayBuilder, ObjectBuilder, OneOfBuilder, Schema, SchemaType, Type,
        };
        use utoipa::openapi::{Ref, RefOr};

        let one_of = OneOfBuilder::new()
            .item(ObjectBuilder::new().schema_type(SchemaType::Type(Type::String)))
            .item(ArrayBuilder::new().items(RefOr::Ref(Ref::from_schema_name(
                <ContentPart as utoipa::ToSchema>::name(),
            ))))
            .build();
        RefOr::T(Schema::OneOf(one_of))
    }
}

#[cfg(feature = "openapi")]
impl utoipa::ToSchema for Input {
    fn schemas(
        schemas: &mut Vec<(
            String,
            utoipa::openapi::RefOr<utoipa::openapi::schema::Schema>,
        )>,
    ) {
        schemas.push((
            <ContentPart as utoipa::ToSchema>::name().into(),
            <ContentPart as utoipa::PartialSchema>::schema(),
        ));
        <ContentPart as utoipa::ToSchema>::schemas(schemas);
    }
}

/// How user input was delivered into a session or active run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum InputDelivery {
    /// Initial prompt that started a new run.
    Prompt,
    /// Mid-run steering input injected at the next safe step boundary.
    Steer,
    /// Queued follow-up input consumed after current work winds down.
    FollowUp,
}
