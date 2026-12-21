// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/cascade/pooled_status.rs

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EffectiveMode {
    PooledActive,
    PooledOriginOnly,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct PooledCacheObservation {
    configured_profile: String,
    pub(crate) effective_mode: EffectiveMode,
    pub(crate) epoch: u64,
    reason: Option<String>,
    generation_changes: Option<u64>,
    pub(crate) hits: Option<u64>,
    misses: Option<u64>,
    deadline_overruns: Option<u64>,
    peer_refusals: Option<u64>,
    origin_fallback_bytes: Option<u64>,
}

impl PooledCacheObservation {
    pub(super) fn from_status(status: Option<&Value>) -> Option<Self> {
        Self::from_record(status?.get("pooled_cache")?)
    }

    pub(crate) fn from_record(record: &Value) -> Option<Self> {
        let observation = Self::deserialize(record).ok()?;
        let valid_epoch = match observation.effective_mode {
            EffectiveMode::PooledActive => observation.epoch > 0,
            EffectiveMode::PooledOriginOnly => true,
        };
        (observation.configured_profile == "pooled" && valid_epoch).then_some(observation)
    }

    pub(super) fn status_line(&self) -> String {
        let mode = match self.effective_mode {
            EffectiveMode::PooledActive => "pooled_active",
            EffectiveMode::PooledOriginOnly => "pooled_origin_only",
        };
        let measured = |value: Option<u64>| {
            value.map_or_else(|| "unknown".to_string(), |value| value.to_string())
        };
        format!(
            "pooled cache: {mode} (epoch={} hits={} misses={} origin_fallback_bytes={})",
            self.epoch,
            measured(self.hits),
            measured(self.misses),
            measured(self.origin_fallback_bytes)
        )
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use serde_json::json;

    #[test]
    fn pooled_status_preserves_the_epoch_and_measured_zero() {
        let status = json!({"pooled_cache": {
            "configured_profile": "pooled", "effective_mode": "pooled_active", "epoch": 3,
            "hits": 0, "misses": 31, "origin_fallback_bytes": 208896
        }});
        let observed = PooledCacheObservation::from_status(Some(&status)).unwrap();
        let output = serde_json::to_value(&observed).unwrap();
        assert_eq!(output["epoch"], 3);
        assert_eq!(output["hits"], 0);
        assert!(output["peer_refusals"].is_null());
        assert_eq!(
            observed.status_line(),
            "pooled cache: pooled_active (epoch=3 hits=0 misses=31 origin_fallback_bytes=208896)"
        );
    }

    #[test]
    fn pooled_status_refuses_invalid_or_inconsistent_sessions() {
        assert!(PooledCacheObservation::from_status(None).is_none());
        for invalid in [
            Value::Null,
            json!({}),
            json!({"configured_profile":"pooled","effective_mode":"pooled_active","epoch":0}),
            json!({"configured_profile":"independent","effective_mode":"pooled_active","epoch":3}),
            json!({"configured_profile":"pooled","effective_mode":"pooled_active","epoch":3,"hits":-1}),
        ] {
            assert!(
                PooledCacheObservation::from_status(Some(&json!({"pooled_cache":invalid})))
                    .is_none()
            );
        }
        let origin = json!({"pooled_cache":{
            "configured_profile":"pooled","effective_mode":"pooled_origin_only","epoch":0,
            "reason":"peer_closed"
        }});
        let observed = PooledCacheObservation::from_status(Some(&origin)).unwrap();
        assert_eq!(observed.reason.as_deref(), Some("peer_closed"));
        assert!(observed.status_line().contains("hits=unknown"));

        let quarantined = json!({"pooled_cache":{
            "configured_profile":"pooled","effective_mode":"pooled_origin_only","epoch":3,
            "reason":"lookup_slots_quarantined"
        }});
        let observed = PooledCacheObservation::from_status(Some(&quarantined)).unwrap();
        assert_eq!(observed.reason.as_deref(), Some("lookup_slots_quarantined"));
        assert!(
            observed
                .status_line()
                .contains("pooled_origin_only (epoch=3")
        );
    }
}
