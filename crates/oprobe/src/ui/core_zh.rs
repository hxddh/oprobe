//! Core's sentences in Chinese. Core writes its advice, warnings and comparisons once, in
//! English, for every front end; the app shows them in its language. Each entry is core's
//! format string with `{}` for what it fills in, and the Chinese one with the same values in the
//! same order. A sentence without an entry is shown as core wrote it.

/// `text`, one of core's sentences, in Chinese (as it is when no entry matches). A value that is
/// itself such a sentence (a trade-off, one operator's warning) is translated too.
pub fn zh(text: &str) -> String {
    for (en, zh) in SENTENCES {
        if let Some(values) = values(en, text) {
            let mut out = String::new();
            let mut values = values.into_iter();
            for (i, part) in zh.split("{}").enumerate() {
                if i > 0 {
                    out += &values.next().map(self::zh).unwrap_or_default();
                }
                out += part;
            }
            return out;
        }
    }
    text.to_owned()
}

/// What `text` has at each `{}` of `pattern`; `None` when it is not that sentence.
fn values<'a>(pattern: &str, text: &'a str) -> Option<Vec<&'a str>> {
    let mut parts = pattern.split("{}");
    let mut rest = text.strip_prefix(parts.next()?)?;
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else {
        return rest.is_empty().then(Vec::new);
    };
    let mut out = Vec::with_capacity(parts.len());
    for part in middle {
        let at = rest.find(part)?;
        out.push(&rest[..at]);
        rest = &rest[at + part.len()..];
    }
    out.push(rest.strip_suffix(last)?);
    Some(out)
}

const SENTENCES: &[(&str, &str)] = &[
    // The remedies' sentences (core's `analysis/findings.rs`), their trade-offs first: a
    // sentence with one ends in it.
    ("{}; trade-off: {}", "{}；代价：{}"),
    (
        "CacheLayer caches the aligned chunks a read touches: a small range read fetches its whole chunk once, and a change written by another process is seen only after the cached metadata expires (a minute)",
        "CacheLayer 缓存读取触及的对齐分块：小的范围读会先取回整个分块一次；其他进程写入的改动要等缓存的元数据过期（一分钟）后才看得到",
    ),
    (
        "each cut request is sent again: more requests per operation, and more bytes when the cut one had started its body",
        "每个被截断的请求都会重发：每个操作的请求变多；若被截断的请求已开始返回内容，字节也会变多",
    ),
    (
        "each read becomes several range requests: more requests per operation",
        "每次读取变成多个范围请求：每个操作的请求变多",
    ),
    (
        "cap the HTTP requests in flight at what the service serves at once (`layers.concurrent_limit.http`): the requests beyond it only wait in its queue. This is advice, not a change to prove: the cap moves the wait from the service's queue to the client's and shortens no operation",
        "把在途 HTTP 请求限制到服务能同时处理的数量（`layers.concurrent_limit.http`）：超出的请求只是在服务的队列里等待。这是建议，不是可证明的改动：上限只是把等待从服务的队列移到客户端，不会缩短任何操作",
    ),
    (
        "cap the HTTP requests in flight below the service's limit and retry with jitter",
        "把在途 HTTP 请求限制在服务的上限以下，并在重试时加入抖动",
    ),
    (
        "cap the HTTP requests in flight so that requests in flight ÷ latency stays under the service's rate",
        "限制在途 HTTP 请求，使“在途请求数 ÷ 延迟”低于服务允许的速率",
    ),
    (
        "spread the hot keys over more keys or prefixes (salting, replicas); this is the workload's key layout, not a layer",
        "把热点键分散到更多的键或前缀（加盐、副本）；这取决于负载的键布局，不是某个 layer",
    ),
    (
        "no layer lifts the cap: OpenDAL's ThrottleLayer only spreads the same bytes over time. Keep the streams to what the cap carries, or raise the cap itself (a wider link, another endpoint)",
        "没有 layer 能突破带宽上限：OpenDAL 的 ThrottleLayer 只是把同样的字节摊到更长时间。把并发流控制在上限之内，或提高上限本身（更宽的链路、另一个端点）",
    ),
    (
        "shape the bandwidth on the client below the shared cap instead of adding streams",
        "在客户端把带宽整形到共享上限以下，而不是增加并发流",
    ),
    (
        "re-issue requests far slower than their peers, after a short retry backoff",
        "对远慢于同类的请求，在短暂退避后重新发出",
    ),
    (
        "bound every I/O call with TimeoutLayer so a hung request is retried at once instead of waited on",
        "用 TimeoutLayer 限定每次 I/O 的时间，让挂起的请求立即重试而不是一直等待",
    ),
    (
        "fetch each read's ranges concurrently instead of one after another",
        "并发获取每次读取的各个范围，而不是逐个获取",
    ),
    (
        "split each large read into concurrent chunked range requests",
        "把每次大的读取拆成并发的分块范围请求",
    ),
    (
        "coalesce nearby small ranges into fewer range requests",
        "把相邻的小范围合并成更少的范围请求",
    ),
    (
        "skip the stat: read with a suffix range (`bytes=-N`) or a length the application already knows, one request fewer per read; this is the application's, not a layer",
        "省去 stat：用后缀范围（`bytes=-N`）或应用已知的长度读取，每次读取少一个请求；这要在应用里改，不是某个 layer",
    ),
    (
        "list with the service's own page size: every page is a request",
        "用服务自己的分页大小列举：每一页都是一个请求",
    ),
    (
        "split each large write into parts uploaded at once",
        "把每次大的写入拆成并发上传的分片",
    ),
    ("upload multipart parts concurrently", "并发上传各个分片"),
    (
        "cache these reads outside OpenDAL (on disk, or in the application): one object read is larger than the in-memory CacheLayer oprobe sizes, so this is advice, not a layer to prove",
        "在 OpenDAL 之外缓存这些读取（磁盘上或应用内）：单个对象的读取已大于 oprobe 能设定的内存 CacheLayer，所以这是建议，不是可证明的 layer",
    ),
    (
        "serve re-read bytes from CacheLayer over an in-memory foyer cache",
        "用基于内存 foyer 缓存的 CacheLayer 提供重复读取的字节",
    ),
    (
        "where a read does not need what the one before it returned, send them at once (`reader_with().concurrent()` and `fetch` for ranges of one object, joined futures for several); this is the application's code, not a layer. Compare a trace saved before the change with one saved after it",
        "若一次读取不依赖前一次的结果，就同时发出（同一对象的多个范围用 `reader_with().concurrent()` 和 `fetch`，多个对象用合并的 future）；这要在应用代码里改，不是某个 layer。请对比改动前后各保存的一份录制",
    ),
    (
        "turn keep-alive on so requests reuse their connections",
        "开启 keep-alive，让请求复用连接",
    ),
    (
        "keep connections alive on the service's side: the service or a proxy in front of it closes them after each response, which no client setting holds open, so this is not a layer",
        "在服务端保持连接：服务或它前面的代理在每次响应后关闭连接，客户端的任何设置都无法保持，所以这不是某个 layer",
    ),
    (
        "multiplex requests over fewer connections with HTTP/2",
        "用 HTTP/2 在更少的连接上多路复用请求",
    ),
    (
        "none in storage: the workers, not the client's CPU, are the bound; raise the workers (`-c`) or lower `--rate`",
        "存储侧没有可改的：瓶颈是工作者数量，不是客户端 CPU；增加工作者（`-c`）或降低 `--rate`",
    ),
    (
        "none in storage yet: vary the load to tell the two apart (`--set shape=ramp:FROM..TO/D`), or lower `--rate` to what the run carried",
        "存储侧暂无可改的：改变负载以区分两者（`--set shape=ramp:FROM..TO/D`），或把 `--rate` 降到这次运行能承载的水平",
    ),
    (
        "none in storage: something beside the run held the client's threads (another process, or a blocking call on its runtime); rerun on a quieter machine before reading the timing",
        "存储侧没有可改的：运行之外的东西占住了客户端的线程（另一个进程，或其运行时上的阻塞调用）；请在更空闲的机器上重跑后再看耗时",
    ),
    (
        "none in storage: the client process is the limit (more cores, less per-operation work)",
        "存储侧没有可改的：瓶颈是客户端进程（增加核数，或减少每个操作的工作）",
    ),
    (
        "retry transient failures after a short first backoff, with jitter: they do not follow the load, so a long backoff only adds latency",
        "对瞬时失败在短暂的首次退避后重试，并加入抖动：它们与负载无关，退避过长只会增加延迟",
    ),
    (
        "raise the I/O timeout above what the service takes to answer: a request cut at the timeout fails or is sent again instead of finishing",
        "把 I/O 超时提高到服务应答所需时间以上：在超时处被截断的请求会失败或重发，而不是完成",
    ),
    (
        "raise the operation timeout above what an operation takes: one cut at the timeout fails instead of finishing",
        "把操作超时提高到一个操作所需时间以上：在超时处被截断的操作会失败，而不是完成",
    ),
    (
        "retry transient failures with OpenDAL's RetryLayer: a server error or a lost connection usually succeeds when sent again",
        "用 OpenDAL 的 RetryLayer 重试瞬时失败：服务端错误或断开的连接，重发后通常会成功",
    ),
    (
        "allow more retry attempts: these transient failures ran out of them",
        "允许更多次重试：这些瞬时失败用尽了重试次数",
    ),
    (
        "raise `layers.throttle.burst` to at least the largest write: OpenDAL's ThrottleLayer refuses a larger one before it sends a byte (a setting to correct, not a change to prove)",
        "把 `layers.throttle.burst` 提高到不小于最大的一次写入：更大的写入会在发出任何字节之前被 OpenDAL 的 ThrottleLayer 拒绝（这是要更正的设置，不是可证明的改动）",
    ),
    (
        "fix the failing requests (credentials, permissions, endpoint, service health)",
        "修复失败的请求（凭据、权限、端点、服务健康状况）",
    ),
    (
        "fix what makes the run invalid, then profile again",
        "先解决使这次运行无效的问题，再重新剖析",
    ),
    (
        "look at what the slow objects have in common (their size, their storage class, the partition or cache they are on): a request for one of them is slow again when it is sent again, so cutting it only adds load; not a layer",
        "看看这些慢对象有什么共同点（大小、存储类别、所在的分区或缓存）：对它们的请求重发后还是慢，截断只会增加负载；不是某个 layer",
    ),
    (
        "keep a retry backoff that outlasts the outages: these failures came together in time, and a shorter first backoff would spend its attempts before the service is back, so operations that now succeed would fail (advice, not a change to prove)",
        "保留能撑过故障的重试退避：这些失败在时间上集中出现，首次退避更短会在服务恢复之前用尽重试次数，现在能成功的操作反而会失败（这是建议，不是可证明的改动）",
    ),
    (
        "link the retries, then record the trace again: add `.with_notify(handle.retry_notify())` to the application's RetryLayer",
        "先关联重试，再重新录制：给应用的 RetryLayer 加上 `.with_notify(handle.retry_notify())`",
    ),
    (
        "check the keys the application asks for and what writes and deletes them: the service answered that the objects do not exist, which no layer changes",
        "检查应用请求的键，以及谁在写入和删除它们：服务的应答是对象不存在，任何 layer 都改变不了这一点",
    ),
    // A plan's warnings (`guard.rs`, `engine/workloads.rs`).
    ("the {} operators together: {}", "{} 个 Operator 合计：{}"),
    (
        "~{} requests reach the request budget ({}): the run would stop early (raise --max-requests or shorten the run)",
        "约 {} 个请求会达到请求预算（{}）：运行会提前停止（调高 --max-requests 或缩短运行）",
    ),
    (
        "~{} transferred reach the byte budget ({}): the run would stop early (raise --max-bytes or shorten the run)",
        "约 {} 的传输量会达到字节预算（{}）：运行会提前停止（调高 --max-bytes 或缩短运行）",
    ),
    (
        "an ETA of {} exceeds the duration budget ({}): the run would stop early (raise --max-duration or shorten the run)",
        "预计用时 {} 超过时长预算（{}）：运行会提前停止（调高 --max-duration 或缩短运行）",
    ),
    (
        "warming up {}: TailCutLayer sets no deadline before its first calls, so the run is measured after it",
        "预热 {}：TailCutLayer 在最初的调用完成前不设截止时间，所以预热之后才开始测量",
    ),
    (
        "the warmup ({}) is as long as the measurement window ({}) or longer: most of the run is not measured; shorten it with `--set warmup=DURATION` or lengthen the window with `-d`",
        "预热（{}）不短于测量窗口（{}）：运行的大部分没有被测量；用 `--set warmup=DURATION` 缩短预热，或用 `-d` 延长窗口",
    ),
    (
        "`{}` cannot read suffix ranges: parquet scans stat each file and read the footer by offset",
        "`{}` 不支持后缀范围读取：parquet 扫描会先 stat 每个文件，再按偏移读取 footer",
    ),
    (
        "`{}` cannot list: list operations were removed",
        "`{}` 不支持列举：已去掉 list 操作",
    ),
    (
        "`{}` cannot delete: delete operations were removed",
        "`{}` 不支持删除：已去掉 delete 操作",
    ),
    (
        "`{}` deletes at most {} key(s) per request: a batch of {} takes {} requests",
        "`{}` 每个请求最多删除 {} 个键：一批 {} 个需要 {} 个请求",
    ),
    (
        "`{}` has no server-side copy: measured whole-object reads of the sources instead",
        "`{}` 没有服务端复制：改为测量源对象的整体读取",
    ),
    (
        "`{}` cannot presign: measured signed reads instead of presigned ones",
        "`{}` 不支持预签名：改为测量签名读取",
    ),
    (
        "`{}` has no conditional writes: measured unconditional writes instead",
        "`{}` 没有条件写入：改为测量无条件写入",
    ),
    (
        "`{}` cannot store user metadata: measured plain writes instead",
        "`{}` 不能存储用户元数据：改为测量普通写入",
    ),
    // How the compared runs differ (`report/view.rs`, `app/runs.rs`).
    (
        "{}: ran a different workload ({})",
        "{}：运行了不同的负载（{}）",
    ),
    (
        "{}: a trace of the same service (the layers above each trace are not recorded)",
        "{}：同一服务的录制（录制层之上的 layer 不会被记录）",
    ),
    (
        "{}: a trace of another service ({})",
        "{}：另一个服务的录制（{}）",
    ),
    ("{}: the same operator", "{}：Operator 相同"),
    (
        "{}: differs in service ({}) and layers ({})",
        "{}：服务（{}）和 layer（{}）不同",
    ),
    ("{}: differs in service ({})", "{}：服务不同（{}）"),
    ("{}: differs in layers ({})", "{}：layer 不同（{}）"),
    (
        "{}: saw {} operations in flight vs {} and another mix of operations",
        "{}：在途操作 {}（对比 {}），操作的构成也不同",
    ),
    (
        "{}: saw {} operations in flight vs {}",
        "{}：在途操作 {}（对比 {}）",
    ),
    ("{}: saw another mix of operations", "{}：操作的构成不同"),
    (
        "{}: reproduces {}: prove its remedies on this run",
        "{}：复现了 {}：请在这次运行上证明它的改法",
    ),
    (
        "{}: reproduces {}: what is missing did not show at this load; run it with more concurrency (-c) or the trace's hot keys before proving",
        "{}：复现情况 {}：缺少的问题在此负载下没有出现；请先用更高的并发（-c）或录制中的热点键运行，再去证明",
    ),
    (
        "{}: prove {} expected {} {} [{}, {}]; this run observed {} against the prove's {} baseline trials (the client itself stood still in that run) ({})",
        "{}：证明 {} 预期 {} {} [{}, {}]；对比证明中的 {} 次基准试验（那次运行中客户端自身停顿），本次运行观测到 {}（{}）",
    ),
    (
        "{}: prove {} expected {} {} [{}, {}]; this run observed {} ({})",
        "{}：证明 {} 预期 {} {} [{}, {}]；本次运行观测到 {}（{}）",
    ),
    ("within the proven interval", "在已证明的区间内"),
    ("beyond the proven interval", "好于已证明的区间"),
    (
        "short of the proven interval: another load, or the gain did not hold here",
        "未达到已证明的区间：负载不同，或收益在这里没有保持",
    ),
    (
        "the client itself stood still for {} s of this run",
        "本次运行中客户端自身停顿了 {} 秒",
    ),
    // Why two traces do or do not compare (`analysis/change.rs`).
    ("the services differ ({} and {})", "服务不同（{} 与 {}）"),
    (
        "{} with no custom endpoint recorded",
        "{}（没有记录自定义端点）",
    ),
    (
        "the client itself stood still for {} s of the before trace",
        "改动前的录制中客户端自身停顿了 {} 秒",
    ),
    (
        "the client itself stood still for {} s of the after trace",
        "改动后的录制中客户端自身停顿了 {} 秒",
    ),
    (
        "the before trace holds fewer than {} successful operations",
        "改动前的录制中成功的操作少于 {} 个",
    ),
    (
        "the after trace holds fewer than {} successful operations",
        "改动后的录制中成功的操作少于 {} 个",
    ),
    (
        "{} % of this run's operations failed, {} % of the proof's",
        "本次运行有 {} % 的操作失败，证明中是 {} %",
    ),
    (
        "{} does not link its retries, so whether one recovered them is not known: add `.with_notify(handle.retry_notify())` to the RetryLayer",
        "{}没有关联重试，无法知道这些失败是否已被重试挽回：请给 RetryLayer 加上 `.with_notify(handle.retry_notify())`",
    ),
    (
        "{} attempts of the before trace failed, and it; {} attempts of the after trace failed, and it",
        "改动前的录制有 {} 次尝试失败，改动后的有 {} 次，两份录制都",
    ),
    (
        "{} attempts of the before trace failed, and it",
        "改动前的录制有 {} 次尝试失败，但它",
    ),
    (
        "{} attempts of the after trace failed, and it",
        "改动后的录制有 {} 次尝试失败，但它",
    ),
    (
        "{} % of the operations fail, {} % did",
        "现在 {} % 的操作失败，之前是 {} %",
    ),
    (
        "the traces vary too much within themselves to tell: record longer ones",
        "录制自身波动太大，无法判断：请录制更长时间",
    ),
    (
        "the load differs ({}× the operations per second), which can explain what changed: compare traces of similar hours",
        "负载不同（每秒操作数为 {} 倍），这可能就是变化的原因：请对比相近时段的录制",
    ),
    (
        "the load differs ({}× the units of work per second), which can explain what changed: compare traces of similar hours",
        "负载不同（每秒业务量为 {} 倍），这可能就是变化的原因：请对比相近时段的录制",
    ),
    (
        "{} is {} % at its estimate and could be worse (up to {} %): record longer traces to tell",
        "{} 的估计变化为 {} %，也可能更差（最多 {} %）：请录制更长时间再判断",
    ),
    (
        "the traffic differs: only {} % of the operation time is of a kind (read, write, stat…, and size) both traces hold enough of",
        "流量不同：两份录制都有足够数据的操作种类（读、写、stat 等及大小）只占操作时间的 {} %",
    ),
    (
        "the traffic differs: only {} % of the units' time is of a label both traces hold enough of",
        "流量不同：两份录制都有足够数据的标签只占业务时间的 {} %",
    ),
    (
        "compared on {} % of the operation time: some {} are in one trace alone",
        "按 {} % 的操作时间对比：有些 {} 只出现在一份录制中",
    ),
    (
        "compared on {} % of the units' time: some {} are in one trace alone",
        "按 {} % 的业务时间对比：有些 {} 只出现在一份录制中",
    ),
    // Why a run is not to be trusted (core's `run_problems` and `run_validity`).
    ("interrupted", "被中断"),
    ("budget", "达到安全预算"),
    ("error", "出错"),
    (
        "The run cannot be judged on performance: {}.",
        "这次运行不能用来判断性能：{}。",
    ),
    (
        "no operation completed in the measurement window",
        "测量窗口内没有操作完成",
    ),
    (
        "{} corrupted objects (CRC32C mismatch); corrupted data is never acceptable",
        "{} 个对象已损坏（CRC32C 不符）；数据损坏绝不可接受",
    ),
    (
        "{}% of operations failed ({} of {}), limit {}%",
        "{}% 的操作失败（{} / {}），上限 {}%",
    ),
    (
        "{}% of operations failed for reasons other than throttling (a run is judged at {}% or fewer), so latency and throughput describe failures",
        "{}% 的操作因限流以外的原因失败（不超过 {}% 才能判断），因此延迟和吞吐反映的是失败",
    ),
    (
        "the measurement window ({} s) is shorter than the warmup ({} s)",
        "测量窗口（{} s）短于预热（{} s）",
    ),
    ("not recorded on its case: {}", "未记录到它的案例：{}"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sentence_keeps_its_values() {
        assert_eq!(
            zh(
                "the 2 operators together: ~1200 requests reach the request budget (1000): the run would stop early (raise --max-requests or shorten the run)"
            ),
            "2 个 Operator 合计：约 1200 个请求会达到请求预算（1000）：运行会提前停止（调高 --max-requests 或缩短运行）"
        );
        assert_eq!(
            zh("a: b: differs in service (url) and layers (layers.retry)"),
            "a: b：服务（url）和 layer（layers.retry）不同"
        );
        assert_eq!(zh("nothing core says"), "nothing core says");
    }

    #[test]
    fn every_entry_carries_the_same_values() {
        for (en, zh) in SENTENCES {
            assert_eq!(en.matches("{}").count(), zh.matches("{}").count(), "{en}");
            assert!(!zh.contains("算子"), "{zh}");
        }
    }

    /// Every remedy's sentence reads in Chinese: core's source is where they are all written.
    #[test]
    fn every_remedy_is_translated() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../oprobe-core/src/analysis/findings.rs"
        );
        let src = std::fs::read_to_string(path).unwrap();
        let from = src.find("fn trade_off(").unwrap();
        let to = from + src[from..].find("/// Evidence values").unwrap();
        let sentences: Vec<&str> = src[from..to]
            .lines()
            .filter_map(|l| {
                let l = l.trim().trim_start_matches("text: ");
                l.strip_prefix('"')?.split_once('"').map(|(s, _)| s)
            })
            // The other strings there are paths and API names.
            .filter(|s| s.split(' ').count() > 3 && !s.contains("client ("))
            .collect();
        assert!(sentences.len() > 30, "{}", sentences.len());
        for s in sentences {
            assert_ne!(zh(s), s, "no Chinese for: {s}");
        }
    }
}
