use openmls::prelude::Ciphersuite;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    Marmot,
    Native,
}

impl Profile {
    pub fn suite(self) -> Ciphersuite {
        match self {
            Self::Marmot => Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519,
            Self::Native => Ciphersuite::MLS_128_MLKEM768X25519_CHACHA20POLY1305_SHA384_MLDSA44,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    ProfileBinding,
}

impl Capability {
    fn name(self) -> &'static str {
        match self {
            Self::ProfileBinding => "profile_binding",
        }
    }
}

/// The verified policy attached to the group by the caller. Stage 1 issues it only in local fixtures.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Admission {
    pub profile: Profile,
    pub policy_version: u32,
    pub ciphersuite: u16,
    pub required: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum PolicyError {
    #[error("wrong group profile or cipher suite")]
    ProfileMismatch,
    #[error("unsupported policy version")]
    PolicyVersion,
    #[error("unknown mandatory capability")]
    Capability,
    #[error("the native profile requires authenticated profile binding")]
    MissingBinding,
}

impl Admission {
    pub fn fixture(profile: Profile) -> Self {
        Self {
            profile,
            policy_version: u32::from(profile == Profile::Native) + 1,
            ciphersuite: profile.suite().into(),
            required: if profile == Profile::Native {
                vec![Capability::ProfileBinding.name().into()]
            } else {
                vec![]
            },
        }
    }

    pub fn check(&self, selected: Profile, minimum: u32) -> Result<(), PolicyError> {
        if self.profile != selected || self.ciphersuite != u16::from(selected.suite()) {
            return Err(PolicyError::ProfileMismatch);
        }
        let supported = Self::fixture(selected).policy_version;
        if self.policy_version < minimum || self.policy_version != supported {
            return Err(PolicyError::PolicyVersion);
        }
        if self
            .required
            .iter()
            .any(|name| name != Capability::ProfileBinding.name())
        {
            return Err(PolicyError::Capability);
        }
        if selected == Profile::Native
            && !self
                .required
                .iter()
                .any(|name| name == Capability::ProfileBinding.name())
        {
            return Err(PolicyError::MissingBinding);
        }
        Ok(())
    }
}

pub(crate) fn verify_vectors(json: &str) -> bool {
    #[derive(Deserialize)]
    struct Vector {
        selected: Profile,
        minimum: u32,
        offered: Admission,
        error: Option<PolicyError>,
    }
    serde_json::from_str::<Vec<Vector>>(json).is_ok_and(|vectors| {
        !vectors.is_empty()
            && vectors.into_iter().all(|vector| {
                vector.offered.check(vector.selected, vector.minimum).err() == vector.error
            })
    })
}
