use foyer::HybridCacheBuilder;
use opendal::layers::CacheLayer;
use opendal::services::{Foyer, FoyerKey, FoyerValue};
use opendal::Operator;

/// The operator as oprobe measured it.
pub async fn build_operator() -> Result<Operator, Box<dyn std::error::Error + Send + Sync>> {
    opendal::install_default();
    let op = Operator::from_uri("memory://")?
        // Innermost first: each layer wraps the ones before it.
        .layer(CacheLayer::new(Operator::new(Foyer::new().cache(HybridCacheBuilder::new().memory(1024 * 1024).with_shards(1).with_weighter(|_: &FoyerKey, v: &FoyerValue| v.len()).with_filter(|_: &FoyerKey, v: &FoyerValue| v.len() <= 1024 * 1024).storage().build().await?))?)?);
    Ok(op)
}
