use serde::{Deserialize, Serialize};

pub const GENERATION: u32 = 6;
pub const HTTP_HEADER: &str = "x-agentpane-protocol";
pub const MAX_DECLARATION_BYTES: usize = 512;
pub const GUIDANCE: &str =
    "Use the matching AgentPane app and service versions. Check for an update before restarting.";
/// Optional operations require an explicit feature declaration.
pub const HISTORY_VIEW_FEATURE: &str = "history_view_v1";
pub const PROVIDER_VALIDATION_FEATURE: &str = "provider_validation_v1";
pub const TASK_INTERACTIONS_FEATURE: &str = "task_interactions_v1";
pub const WORKFLOW_COMPARISONS_FEATURE: &str = "workflow_comparisons_v1";
pub const HISTORY_INSIGHTS_FEATURE: &str = "history_insights_v1";
pub const MULTI_WORKFLOW_FEATURE: &str = "multi_workflow_v1";
pub const SINGLE_AGENT_PRESETS_FEATURE: &str = "single_agent_presets_v1";
pub const NATIVE_COMPANION_FEATURE: &str = "native_companion_v1";
pub(crate) const DESKTOP_FEATURE: &str = "native_desktop_v1";
pub(crate) const NATIVE_CHAT_FEATURE: &str = "native_chat_v1";
pub(crate) const WORKSPACE_SETUP_FEATURE: &str = "workspace_setup_v1";
pub const DESKTOP_TARGET_FEATURE: &str = "desktop_target_v1";
pub const SCHEDULE_OCCURRENCE_STOP_INTENT_FEATURE: &str = "schedule_occurrence_stop_intent_v1";
pub const SCHEDULE_EXECUTION_AUTHORIZATION_FEATURE: &str = "schedule_execution_authorization_v1";

pub(crate) const APPLICATION_READS_FEATURE: &str = "application_reads_v1";
pub(crate) const READ_ADMIN_FEATURE: &str = "read_admin_v1";
/// A connection that decides shared reads declares exactly these features.
pub(crate) const READ_ADMIN_FEATURES: &[&str] = &[
    "control_requests_v1",
    NATIVE_COMPANION_FEATURE,
    DESKTOP_FEATURE,
    READ_ADMIN_FEATURE,
];

pub(crate) const DESKTOP_FEATURES: &[&str] = &[
    "control_requests_v1",
    NATIVE_COMPANION_FEATURE,
    DESKTOP_FEATURE,
    WORKSPACE_SETUP_FEATURE,
    DESKTOP_TARGET_FEATURE,
    HISTORY_VIEW_FEATURE,
    PROVIDER_VALIDATION_FEATURE,
    MULTI_WORKFLOW_FEATURE,
    SINGLE_AGENT_PRESETS_FEATURE,
    TASK_INTERACTIONS_FEATURE,
    HISTORY_INSIGHTS_FEATURE,
    WORKFLOW_COMPARISONS_FEATURE,
    SCHEDULE_EXECUTION_AUTHORIZATION_FEATURE,
    SCHEDULE_OCCURRENCE_STOP_INTENT_FEATURE,
    crate::knowledge::TASK_KNOWLEDGE_FEATURE,
    NATIVE_CHAT_FEATURE,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    Browser,
    HumanCli,
    Attachment,
    SharedReader,
}

impl ClientKind {
    pub fn features(self) -> &'static [&'static str] {
        match self {
            Self::Browser => &[
                "http_operational_v1",
                HISTORY_VIEW_FEATURE,
                PROVIDER_VALIDATION_FEATURE,
                MULTI_WORKFLOW_FEATURE,
                SINGLE_AGENT_PRESETS_FEATURE,
                TASK_INTERACTIONS_FEATURE,
                HISTORY_INSIGHTS_FEATURE,
                WORKFLOW_COMPARISONS_FEATURE,
                DESKTOP_TARGET_FEATURE,
                SCHEDULE_EXECUTION_AUTHORIZATION_FEATURE,
                SCHEDULE_OCCURRENCE_STOP_INTENT_FEATURE,
                crate::knowledge::TASK_KNOWLEDGE_FEATURE,
            ],
            Self::HumanCli => &[
                "control_requests_v1",
                SINGLE_AGENT_PRESETS_FEATURE,
                NATIVE_COMPANION_FEATURE,
            ],
            Self::Attachment => &["control_requests_v1", "attachment_v1"],
            Self::SharedReader => &[APPLICATION_READS_FEATURE],
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Declaration {
    pub generation: u32,
    pub client_kind: ClientKind,
    pub required_features: Vec<String>,
}

impl Declaration {
    pub(crate) fn declares_exactly(&self, features: &[&str]) -> bool {
        self.required_features.len() == features.len()
            && features
                .iter()
                .all(|feature| self.required_features.iter().any(|f| f == feature))
    }

    pub(crate) fn supported_features(&self) -> &'static [&'static str] {
        if self.client_kind == ClientKind::HumanCli && self.declares_exactly(READ_ADMIN_FEATURES) {
            READ_ADMIN_FEATURES
        } else if self.client_kind == ClientKind::HumanCli
            && self.required_features.iter().any(|f| f == DESKTOP_FEATURE)
        {
            DESKTOP_FEATURES
        } else {
            self.client_kind.features()
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    pub kind: HelloKind,
    #[serde(flatten)]
    pub declaration: Declaration,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HelloKind {
    Hello,
}

#[derive(Debug, Serialize)]
pub struct Descriptor {
    pub generation: u32,
    pub server_version: String,
    pub instance_id: String,
    pub supported_features: Vec<&'static str>,
}

impl Descriptor {
    pub fn new(instance_id: String, kind: ClientKind) -> Self {
        Self {
            generation: GENERATION,
            server_version: crate::VERSION.to_owned(),
            instance_id,
            supported_features: kind.features().to_vec(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ProtocolError {
    pub reason: &'static str,
    pub observed_generation: Option<u32>,
    pub expected_generation: u32,
    pub guidance: &'static str,
}

impl ProtocolError {
    pub fn new(reason: &'static str, observed_generation: Option<u32>) -> Self {
        Self {
            reason,
            observed_generation,
            expected_generation: GENERATION,
            guidance: GUIDANCE,
        }
    }
}

pub fn validate(value: &Declaration, expected_kind: ClientKind) -> Result<(), ProtocolError> {
    if value.client_kind != expected_kind {
        return Err(ProtocolError::new(
            "wrong_client_kind",
            Some(value.generation),
        ));
    }
    if value.generation != GENERATION {
        return Err(ProtocolError::new(
            "incompatible_generation",
            Some(value.generation),
        ));
    }
    let supported = value.supported_features();
    if (value.client_kind == ClientKind::SharedReader && !value.declares_exactly(supported))
        || value.required_features.len() > 16
        || value
            .required_features
            .iter()
            .any(|feature| feature.len() > 64 || !supported.contains(&feature.as_str()))
    {
        return Err(ProtocolError::new(
            "missing_required_feature",
            Some(value.generation),
        ));
    }
    Ok(())
}

pub fn parse_declaration(bytes: &[u8], kind: ClientKind) -> Result<Declaration, ProtocolError> {
    if bytes.len() > MAX_DECLARATION_BYTES {
        return Err(ProtocolError::new("malformed", None));
    }
    let declaration: Declaration =
        serde_json::from_slice(bytes).map_err(|_| ProtocolError::new("malformed", None))?;
    validate(&declaration, kind)?;
    Ok(declaration)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_generation_and_closed_features() {
        let matching = br#"{"generation":6,"client_kind":"browser","required_features":["http_operational_v1"]}"#;
        assert!(parse_declaration(matching, ClientKind::Browser).is_ok());
        for generation in [0, 1, 2, 3, 4, 5, 7] {
            let mut value: serde_json::Value = serde_json::from_slice(matching).unwrap();
            value["generation"] = generation.into();
            let error =
                parse_declaration(&serde_json::to_vec(&value).unwrap(), ClientKind::Browser)
                    .unwrap_err();
            assert_eq!(error.reason, "incompatible_generation");
            assert_eq!(error.observed_generation, Some(generation));
        }
        let wrong_kind = parse_declaration(matching, ClientKind::HumanCli).unwrap_err();
        assert_eq!(wrong_kind.reason, "wrong_client_kind");
        let retired =
            br#"{"generation":6,"client_kind":"browser","required_features":["conversation_v1"]}"#;
        assert_eq!(
            parse_declaration(retired, ClientKind::Browser)
                .unwrap_err()
                .reason,
            "missing_required_feature"
        );
        let mut value: serde_json::Value = serde_json::from_slice(matching).unwrap();
        value["required_features"] = serde_json::json!(["native_provider_supported"]);
        assert_eq!(
            parse_declaration(&serde_json::to_vec(&value).unwrap(), ClientKind::Browser)
                .unwrap_err()
                .reason,
            "missing_required_feature"
        );
        value["required_features"] = serde_json::json!([
            "http_operational_v1",
            HISTORY_VIEW_FEATURE,
            PROVIDER_VALIDATION_FEATURE
        ]);
        assert!(
            parse_declaration(&serde_json::to_vec(&value).unwrap(), ClientKind::Browser).is_ok()
        );
        assert_eq!(
            parse_declaration(&serde_json::to_vec(&value).unwrap(), ClientKind::HumanCli)
                .unwrap_err()
                .reason,
            "wrong_client_kind"
        );
        value["required_features"] = serde_json::json!([]);
        value["extra"] = true.into();
        assert_eq!(
            parse_declaration(&serde_json::to_vec(&value).unwrap(), ClientKind::Browser)
                .unwrap_err()
                .reason,
            "malformed"
        );
    }

    #[test]
    fn strict_hello_is_separate_from_business_requests() {
        let hello = serde_json::to_value(Hello {
            kind: HelloKind::Hello,
            declaration: Declaration {
                generation: GENERATION,
                client_kind: ClientKind::Attachment,
                required_features: vec!["attachment_v1".into()],
            },
        })
        .unwrap();
        assert!(serde_json::from_value::<Hello>(hello.clone()).is_ok());
        let mut extra = hello;
        extra["unexpected"] = true.into();
        assert!(serde_json::from_value::<Hello>(extra).is_err());
        assert!(serde_json::from_slice::<Hello>(br#"{"kind":"status"}"#).is_err());
    }
}
