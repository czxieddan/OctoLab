use std::fmt::Write;

use anyhow::Result;
use octolab_jsd::structural_diff;

use crate::storage::Store;

pub fn describe(store: &Store, left_id: u64, right_id: u64) -> Result<String> {
    let left = store.require(left_id)?;
    let right = store.require(right_id)?;
    let differences = structural_diff(left.payload()?, right.payload()?);
    if differences.is_empty() {
        return Ok(format!(
            "#{left_id} → #{right_id} · Payloads have the same JSON structure."
        ));
    }
    let mut report = format!("#{left_id} → #{right_id} · {} changes\n", differences.len());
    for difference in differences {
        let before = difference
            .left_type
            .map_or_else(|| "—".into(), |kind| kind.to_string());
        let after = difference
            .right_type
            .map_or_else(|| "—".into(), |kind| kind.to_string());
        let pointer = serde_json::to_string(difference.path())?;
        write!(
            report,
            "\n{:<12}  {pointer}   {before} → {after}",
            difference.kind
        )?;
    }
    Ok(report)
}
