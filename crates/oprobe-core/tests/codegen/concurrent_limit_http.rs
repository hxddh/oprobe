use opendal::layers::ConcurrentLimitLayer;
use opendal::Operator;

/// The operator as oprobe measured it.
pub fn build_operator() -> opendal::Result<Operator> {
    opendal::install_default();
    let op = Operator::from_uri("s3://bucket/prefix")?
        // Innermost first: each layer wraps the ones before it.
        // The HTTP permits are taken inside the service: waiting for one counts against
        // the timeout and tail-cut layers.
        .layer(ConcurrentLimitLayer::new(1 << 20).with_http_concurrent_limit(24));
    Ok(op)
}
