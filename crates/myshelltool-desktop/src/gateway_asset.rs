use myshelltool_core::ConnectionAsset;

pub const GATEWAY_TAG: &str = "gateway";
pub const SCOPE_PREFIX: &str = "gateway-allow:";

/// A partial gateway marker is still treated as restricted until its scope can be verified.
pub fn is_gateway_asset(asset: &ConnectionAsset) -> bool {
    asset.tags.iter().any(|tag| is_gateway_tag(tag))
}

pub fn is_gateway_tag(tag: &str) -> bool {
    tag == GATEWAY_TAG || tag.starts_with(SCOPE_PREFIX)
}
