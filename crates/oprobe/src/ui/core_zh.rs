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
        "cache these reads in the application, or move it to OpenDAL 0.60: CacheLayer came with it, and the OpenDAL this application is built with has none (to see what it would bring, prove a replay with `--with layers.cache.memory=SIZE`)",
        "请在应用里缓存这些读取，或升级到 OpenDAL 0.60：CacheLayer 从该版本开始提供，应用现在使用的 OpenDAL 没有它（想知道效果，可以用 `--with layers.cache.memory=SIZE` 证明一次回放）",
    ),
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
        "compared by operation, not by unit of work: the before trace holds no labelled unit",
        "按操作比较，而不是按业务：改动前的录制没有带标签的业务",
    ),
    (
        "compared by operation, not by unit of work: the after trace holds no labelled unit",
        "按操作比较，而不是按业务：改动后的录制没有带标签的业务",
    ),
    (
        "compared by operation, not by unit of work: only {} % of the operation time is inside a label",
        "按操作比较，而不是按业务：只有 {} % 的操作时间在标签之内",
    ),
    (
        "the before trace holds {} of work, fewer than the {} a comparison needs: record a longer one",
        "改动前的录制只有 {} 业务，少于比较所需的 {} 个：请录制更长时间",
    ),
    (
        "the after trace holds {} of work, fewer than the {} a comparison needs: record a longer one",
        "改动后的录制只有 {} 业务，少于比较所需的 {} 个：请录制更长时间",
    ),
    (
        "the p99 is not compared: it needs {} units of work",
        "未比较 p99：它需要 {} 次业务",
    ),
    (
        "a trace's operations came in a few bursts: record a longer one",
        "有一份录制的操作集中在几个时间段：请录制更长时间",
    ),
    (
        "a trace's units of work came in a few bursts: record a longer one",
        "有一份录制的业务集中在几个时间段：请录制更长时间",
    ),
    (
        "{} of {} operations ran outside any label, and are in no unit of work: a task the application spawns starts without one (wrap it in `oprobe_trace::same_label`)",
        "{}/{} 个操作不在任何标签内，不属于任何一次业务：应用新建的任务不会自动带上标签（请用 `oprobe_trace::same_label` 包住它）",
    ),
    (
        "{} of the bytes read had been read before; {}",
        "读取的字节中有 {} 之前已经读过；{}",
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
    // What a proof notes (`app/prove`), then why a step of it was kept or dropped
    // (`ProveStep::explain`): a result of several parts, each a sentence of its own.
    ("{}: the verdict is inconclusive", "{}：因此无法定论"),
    (
        "the run's operations fail for want of a retry: judged on how many fail, since the latency and goodput of such a run describe failures",
        "本次运行的操作因缺少重试而失败：按失败的多少判断，因为这种运行的延迟和有效吞吐反映的是失败本身",
    ),
    (
        "cost: the retries outlast {} without the service, {} before: an operation that meets a longer outage fails (more `layers.retry.max_times` outlast more)",
        "代价：重试能扛过 {} 的服务中断，之前是 {}：遇到更长的中断，操作会失败（加大 `layers.retry.max_times` 能扛得更久）",
    ),
    (
        "cost: the retries outlast {} without the service, {} with OpenDAL's defaults: an operation that meets a longer outage fails (more `layers.retry.max_times` outlast more)",
        "代价：重试能扛过 {} 的服务中断，用 OpenDAL 默认值是 {}：遇到更长的中断，操作会失败（加大 `layers.retry.max_times` 能扛得更久）",
    ),
    (
        "cost: {}× the requests per operation ({} → {}), and a service bills each",
        "代价：每个操作的请求数变为 {} 倍（{} → {}），而服务按请求收费",
    ),
    (
        "cost: the application's OpenDAL {} has no CacheLayer (0.60 adds it): this was proven on {}, and needs that upgrade",
        "代价：应用使用的 OpenDAL {} 没有 CacheLayer（0.60 才有）：这是在 {} 上证明的，需要先升级",
    ),
    (
        "cost: the application's OpenDAL {} has a TailCutLayer that cuts nothing in its first 10 s: what was proven on {} begins there, and only for a layer that lives longer than that",
        "代价：应用使用的 OpenDAL {} 的 TailCutLayer 在最初 10 s 内不会截断任何请求：在 {} 上证明的效果从那之后才开始，而且该层必须存活超过这段时间",
    ),
    ("failed operations {} → {}", "失败的操作 {} → {}"),
    (
        "a replay does the work that was recorded, no more: judged on how long it takes, not on goodput",
        "回放只做录制到的工作，不会更多：按耗时判断，而不是按有效吞吐",
    ),
    (
        "the recording holds {} units of work: it takes at least {} to be judged on how long one takes, so this is judged on the operations; record for {} to have them",
        "录制中有 {} 次业务：至少要 {} 次才能按单次业务的耗时判断，因此这里按操作判断；录制 {} 就能达到",
    ),
    (
        "the application did not say how its operator is built: remedies are shown against OpenDAL's defaults, not against its own layers and options (say so with oprobe-trace's `Config::declare`)",
        "应用没有说明它的 Operator 是如何构建的：改法对照的是 OpenDAL 的默认值，而不是它自己的 layer 和选项（用 oprobe-trace 的 `Config::declare` 说明）",
    ),
    (
        "a budget stopped the prove after {} pair of trials ({}): the verdict reads what was measured",
        "预算在 {} 对试验后停止了证明（{}）：结论依据已测得的数据",
    ),
    (
        "a budget stopped the prove after {} pairs of trials ({}): the verdict reads what was measured",
        "预算在 {} 对试验后停止了证明（{}）：结论依据已测得的数据",
    ),
    (
        "the budget ran out before one pair of trials could run",
        "还没跑完一对试验，预算就用完了",
    ),
    (
        "{} trial ended throttled: the prove cooled down before the next one ({} in all), so no trial started against a limit the one before it had drained",
        "{} 次试验结束时被限流：证明先冷却再开始下一次（共 {}），因此没有试验在上一次耗尽的限额上开始",
    ),
    (
        "{} trials ended throttled: the prove cooled down before the next one ({} in all), so no trial started against a limit the one before it had drained",
        "{} 次试验结束时被限流：证明先冷却再开始下一次（共 {}），因此没有试验在上一次耗尽的限额上开始",
    ),
    (
        "{} trial measured again because the client itself stood still, whichever operator ran",
        "{} 次试验因客户端自身停顿而重新测量，与当时运行的 Operator 无关",
    ),
    (
        "{} trials measured again because the client itself stood still, whichever operator ran",
        "{} 次试验因客户端自身停顿而重新测量，与当时运行的 Operator 无关",
    ),
    (
        "the client itself stood still in {} trial that count: the interval is wider for it",
        "计入的试验中有 {} 次客户端自身停顿：区间因此更宽",
    ),
    (
        "the client itself stood still in {} trials that count: the interval is wider for it",
        "计入的试验中有 {} 次客户端自身停顿：区间因此更宽",
    ),
    (
        "the time judged and the p99 are those of a unit of work the application labels, not of an operation; a unit's p50 {} → {}",
        "所判断的耗时和 p99 都是应用标记的单次业务的，而不是单个操作的；单次业务的 p50 {} → {}",
    ),
    (
        "p99 is that of a unit of work the application labels, not of an operation; a unit's p50 {} → {}",
        "p99 是应用标记的单次业务的，而不是单个操作的；单次业务的 p50 {} → {}",
    ),
    (
        "only {} pair of trials could be judged: at least {} are needed to decide",
        "只有 {} 对试验可以判断：至少需要 {} 对才能定论",
    ),
    (
        "only {} pairs of trials could be judged: at least {} are needed to decide",
        "只有 {} 对试验可以判断：至少需要 {} 对才能定论",
    ),
    (
        "the budget allowed only {} pair of trials: at least {} are needed to decide",
        "预算只够 {} 对试验：至少需要 {} 对才能定论",
    ),
    (
        "the budget allowed only {} pairs of trials: at least {} are needed to decide",
        "预算只够 {} 对试验：至少需要 {} 对才能定论",
    ),
    (
        "the proof stopped after {} of at most {} pairs: at the noise it measured (±{} % a pair), {} pairs could not show a change smaller than about {} %, and the pairs so far rule out one that large",
        "证明在 {} 对后停止（最多 {} 对）：按测得的噪声（每对 ±{} %），{} 对也看不出小于约 {} % 的变化，而已有的数据排除了这么大的变化",
    ),
    (
        "the sequential test did not decide within {} pairs: the interval still includes no change",
        "序贯检验在 {} 对内没有定论：区间仍包含“没有变化”",
    ),
    (
        "pair {} was not judged: the {} operator's trial has no {} to compare (it measured {}); the proof stops at the pairs before it",
        "第 {} 对没有判断：{} Operator 的试验没有可比较的 {}（测得 {}）；证明只采用它之前的各对",
    ),
    (
        "trade-off: with the change, {}, beyond chance: choose it for the objective, or keep the current operator",
        "有得有失：改动后，{}，超出偶然：为了目标可以选它，否则保留当前的 Operator",
    ),
    (
        "{} % of its operations fail ({} % did)",
        "{} % 的操作失败（之前是 {} %）",
    ),
    (
        "the objective decided before {}: the proof ran on to {} pairs so that a cost to it could show",
        "目标先于 {} 有了定论：证明继续到 {} 对，以便看出它的代价",
    ),
    ("the p99", "p99"),
    ("goodput", "有效吞吐"),
    ("current", "当前"),
    ("changed", "改动后的"),
    (
        "the changed operator throttled {} % of its requests (the current one {} %), over --max-throttle {} %",
        "改动后的 Operator 有 {} % 的请求被限流（当前的为 {} %），超过 --max-throttle {} %",
    ),
    (
        "the changed operator failed {} % of its operations (the current one {} %), over the {} % of errors the run allows",
        "改动后的 Operator 有 {} % 的操作失败（当前的为 {} %），超过运行允许的 {} % 错误",
    ),
    (
        "trade-off: the objective improved at the cost of {} {} % [{} %, {} %]: choose it for the objective, or keep the current operator",
        "有得有失：目标改善了，代价是 {} {} % [{} %, {} %]：为了目标可以选它，否则保留当前的 Operator",
    ),
    (
        "the A trials run the run's own operator, but the run's slowest operations took up to {} and a trial ends at {}: {}; a longer --trial shows them, at the cost of slower trials",
        "A 组试验用的就是这次运行的 Operator，但运行中最慢的操作长达 {}，而一次试验在 {} 时结束：{}；用更长的 --trial 可以看到它们，代价是试验更慢",
    ),
    (
        "its p99 ({}) shows there only as ≥ {}",
        "它的 p99（{}）在试验中只显示为 ≥ {}",
    ),
    (
        "its errors ({} %, {} of them when their retries ran out) came after operations a trial cuts first, so the A trials show {} %",
        "它的错误（{} %，其中 {} 个是重试用尽）出现在试验先截断的操作之后，因此 A 组试验显示 {} %",
    ),
    (
        "its errors ({} %) came after operations a trial cuts first, so the A trials show {} %",
        "它的错误（{} %）出现在试验先截断的操作之后，因此 A 组试验显示 {} %",
    ),
    (
        "p99 sits on a cliff: lengthen the trial (--trial). In {} of {} trials the latencies around the p99 differ by more than {}× (up to {}×), so the p99 of a trial is one side or the other by chance",
        "p99 正好落在断崖上：请延长试验（--trial）。{} / {} 次试验中，p99 附近的延迟相差超过 {} 倍（最多 {} 倍），因此一次试验的 p99 落在哪一侧全凭偶然",
    ),
    (
        "the A/B order of the pairs is balanced in blocks of two (one AB, one BA), the order within a block drawn from the run's seed ({}); the interval is the sequential, order-adjusted 95 % interval of a prove of at most {} pairs, and the verdict is whether it excludes no change; the changed operator's TailCutLayer keeps its warmed state from one of its trials to the next, as a long-lived operator's does",
        "各对的 A/B 顺序按每两对平衡（一个 AB、一个 BA），块内顺序由运行的种子（{}）决定；区间是最多 {} 对的证明的序贯、按顺序修正的 95 % 区间，结论取决于它是否排除“没有变化”；改动后 Operator 的 TailCutLayer 在各次试验之间保留已预热的状态，与长期运行的 Operator 一样",
    ),
    (
        "the A/B order of the pairs is balanced in blocks of two (one AB, one BA), the order within a block drawn from the run's seed ({}); the interval is the sequential, order-adjusted 95 % interval of a prove of at most {} pairs, and the verdict is whether it excludes no change",
        "各对的 A/B 顺序按每两对平衡（一个 AB、一个 BA），块内顺序由运行的种子（{}）决定；区间是最多 {} 对的证明的序贯、按顺序修正的 95 % 区间，结论取决于它是否排除“没有变化”",
    ),
    (
        "takeaway: the change moves the objective by less than 5 % either way at this load: it neither helps nor hurts here; decide on its cost (the secondary metrics)",
        "结论：在此负载下，这个改动对目标的影响不到 5 %：在这里既无益也无害；请按它的代价（次要指标）决定",
    ),
    (
        "takeaway: a change of about {} % or more is ruled out, and {} pairs cannot show a smaller one (--pairs, at most {}, can): keep the current operator, or decide on the change's cost (the secondary metrics)",
        "结论：已排除约 {} % 或更大的变化，而 {} 对看不出更小的变化（用 --pairs，最多 {}，可以）：保留当前的 Operator，或按改动的代价（次要指标）决定",
    ),
    (
        "takeaway: a change of about {} % or more is ruled out, and {} pairs cannot show a smaller one: keep the current operator, or decide on the change's cost (the secondary metrics)",
        "结论：已排除约 {} % 或更大的变化，而 {} 对看不出更小的变化：保留当前的 Operator，或按改动的代价（次要指标）决定",
    ),
    (
        "takeaway: the prove stopped before it could decide: more pairs (--pairs) can decide it",
        "结论：证明在能定论之前就停止了：更多的对数（--pairs）可以定论",
    ),
    (
        "takeaway: {} pairs could not tell the change from noise (the interval spans {} points): trials of {} (--trial {}) or more pairs (--pairs, at most {}) can decide it, if the change is as large as its estimate ({} %)",
        "结论：{} 对无法把变化与噪声分开（区间跨 {} 个百分点）：若变化与估计一样大，每次 {} 的试验（--trial {}）或更多的对数（--pairs，最多 {}）可以定论（估计为 {} %）",
    ),
    (
        "takeaway: {} pairs could not tell the change from noise (the interval spans {} points): trials of {} (--trial {}) can decide it, if the change is as large as its estimate ({} %)",
        "结论：{} 对无法把变化与噪声分开（区间跨 {} 个百分点）：若变化与估计一样大，每次 {} 的试验（--trial {}）可以定论（估计为 {} %）",
    ),
    (
        "takeaway: too little data to tell: {} pairs of {} trials could not tell the change from noise (the interval spans {} points), and the {} holds only {}; {}",
        "结论：数据太少，无法判断：{} 对、每次 {} 的试验无法把变化与噪声分开（区间跨 {} 个百分点），而{}只有 {}；{}",
    ),
    ("recording", "录制"),
    ("run", "运行"),
    (
        "{} or more pairs (--pairs, at most {})",
        "{}，或用更多的对数（--pairs，最多 {}）",
    ),
    (
        "a recording of about {}, replayed whole, can decide it",
        "约 {} 的录制，完整回放，可以定论",
    ),
    (
        "a run of about {} (-d {}) can decide it",
        "约 {} 的运行（-d {}）可以定论",
    ),
    (
        "a change this small is not worth measuring here: decide on its cost",
        "这么小的变化不值得在这里测量：请按它的代价决定",
    ),
    ("this environment's numbers: {}", "这是本环境的数字：{}"),
    (
        "the replay did the recorded work, but took another time than when recorded ({}): what is found and proved here holds for this environment; for production's numbers, replay it as near to production's service, with production's operator options",
        "回放完成了录制的工作，但耗时与录制时不同（{}）：这里的发现和证明只对本环境成立；要得到生产环境的数字，请在同样靠近生产服务的位置，用生产环境的 Operator 选项回放",
    ),
    ("{}, {} when recorded", "{}，录制时为 {}"),
    (
        "--save `{}` skipped: verdict is {}, not improved",
        "已跳过 --save `{}`：结论是 {}，不是改善",
    ),
    (
        "--save `{}` failed: {}; the proof is kept",
        "--save `{}` 失败：{}；证明已保留",
    ),
    (
        "`{}` also got what the tested operator had and it had not: {}",
        "`{}` 还补上了被测 Operator 有而它没有的设置：{}",
    ),
    (
        "no value of {} tried merged requests within --max-throttle: the last resort is tested",
        "试过的 {} 取值中，没有一个能在 --max-throttle 之内合并请求：测试的是最后的备选值",
    ),
    (
        "no value met --max-throttle {} % under the fitted rate limit ({} requests/s): the least throttled one is tested",
        "没有取值满足 --max-throttle {} %（拟合出的速率上限为每秒 {} 个请求）：测试的是限流最少的一个",
    ),
    (
        "no value met --max-throttle {} %: the least throttled one is tested",
        "没有取值满足 --max-throttle {} %：测试的是限流最少的一个",
    ),
    (
        "no sizing trial ran (the trial limit or the budget came first): the start value is tested",
        "没有进行取值试验（先到了试验次数上限或预算）：测试的是起始值",
    ),
    (
        "each trial lasts {}, not the default {}: the run's operations took {} at the median, and a shorter trial finishes too few of them to compare (--trial sets it)",
        "每次试验持续 {}，而不是默认的 {}：运行中操作的中位耗时为 {}，更短的试验完成得太少，无法比较（可用 --trial 设置）",
    ),
    (
        "each trial lasts {}, not the default {}: {} (--trial sets it)",
        "每次试验持续 {}，而不是默认的 {}：{}（可用 --trial 设置）",
    ),
    (
        "twice the longest hang, so that a trial without the timeout pays it in full",
        "取最长挂起时间的两倍，让没有超时设置的试验完整承受它",
    ),
    (
        "TailCutLayer re-issues through RetryLayer: its first backoff is shortened so a cut request is retried at once; trials warm up 2 s so the layer has its first samples",
        "TailCutLayer 通过 RetryLayer 重发：缩短了首次退避，让被截断的请求立即重试；试验预热 2 s，让该 layer 先有样本",
    ),
    ("stopped after {} changes", "尝试 {} 项改动后停止"),
    ("{} was not tried: {}", "没有尝试 {}：{}"),
    (
        "no further change was tried on the changed operator: {}",
        "没有在改动后的 Operator 上继续尝试其他改动：{}",
    ),
    (
        "run {} cannot be judged on performance: {}",
        "运行 {} 不能用来判断性能：{}",
    ),
    (
        "the budget ended the proof before every remedy was tried",
        "还没试完所有改法，预算就结束了证明",
    ),
    (
        "the final operator was not proven as a whole: this is step {} alone, proven on the run's operator",
        "最终的 Operator 没有作为整体得到证明：这里只是第 {} 步，在运行的 Operator 上证明",
    ),
    (
        "no pair of its trials could be judged",
        "它的试验没有一对可以判断",
    ),
    ("{}; {} per operation", "{}；每个操作 {}"),
    ("{}, but {}: a trade-off, {}", "{}，但{}：有得有失，{}"),
    ("{}: a trade-off, {}", "{}：有得有失，{}"),
    (
        "kept so that what follows is measured without the refusals",
        "予以保留，使后面的测量不受拒绝影响",
    ),
    ("yours to choose", "由你选择"),
    ("{}: worse", "{}：变差"),
    ("{}: within the noise", "{}：在噪声范围内"),
    ("p99 {} → {}, goodput {}", "p99 {} → {}，有效吞吐 {}"),
    (
        "goodput {} → {} ops/s, p99 {}",
        "有效吞吐 {} → {} ops/s，p99 {}",
    ),
    ("goodput {} → {} ops/s", "有效吞吐 {} → {} ops/s"),
    (
        "time per unit of work {} → {}, p99 {}",
        "单次业务耗时 {} → {}，p99 {}",
    ),
    ("time per unit of work {} → {}", "单次业务耗时 {} → {}"),
    ("unchanged", "不变"),
    ("not settled ({} → {})", "未定（{} → {}）"),
    ("{} −{}, {} +{}", "{} −{}，{} +{}"),
    ("{} −{}", "{} −{}"),
    ("{} +{}", "{} +{}"),
    ("queue", "排队"),
    ("cache", "缓存"),
    ("connect", "建连"),
    ("upload", "上传"),
    ("server", "服务端"),
    ("download", "下载"),
    ("retry", "重试退避"),
    ("client", "客户端"),
    // Two sentences joined (last: any other that has a semicolon of its own is above).
    ("{}; {}", "{}；{}"),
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

    /// The string literals of Rust source outside its comments and tests, each with what comes
    /// before it on its line and the line above.
    fn literals(src: &str) -> Vec<(String, String)> {
        let src = src.split("#[cfg(test)]").next().unwrap_or_default();
        let lines: Vec<&str> = (src.lines())
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect();
        let mut out = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            let mut rest = *l;
            while let Some((before, after)) = rest.split_once('"') {
                let Some((text, after)) = after.split_once('"') else {
                    break;
                };
                let above = lines[i.saturating_sub(2)..i].join(" ");
                out.push((format!("{above} {before}"), text.to_owned()));
                rest = after;
            }
        }
        out
    }

    /// Whether what the format string `s` makes has Chinese: a value that ends a word is its
    /// plural (or none), one right after another may be empty, any other is a number.
    fn has_chinese(s: &str) -> bool {
        let mut made = vec![String::new()];
        let mut rest = s;
        while let Some((before, after)) = rest.split_once('{') {
            let after = after.split_once('}').map_or("", |(_, a)| a);
            let ends = before.chars().last().is_none_or(char::is_alphabetic);
            let of: &[&str] = if ends && !made[0].is_empty() | !before.is_empty() {
                &["", "s"]
            } else {
                &["1"]
            };
            made = (made.iter())
                .flat_map(|m| of.iter().map(move |v| format!("{m}{before}{v}")))
                .collect();
            rest = after;
        }
        made.iter().any(|m| {
            let m = format!("{m}{rest}");
            zh(&m) != m
        })
    }

    /// Everything a proof says beside its numbers reads in Chinese: the sentences of core's
    /// `app/prove` that are not errors (said in English everywhere) or the terminal's own.
    #[test]
    fn every_note_and_reason_of_a_proof_is_translated() {
        let core = concat!(env!("CARGO_MANIFEST_DIR"), "/../oprobe-core/src/");
        // Parts of a sentence, and what is the same in Chinese.
        let parts = [
            "trade-off: with the change, ",
            "the time judged and the p99 are those",
            "the verdict is inconclusive",
            "p99 {} → {}",
            r"{mark} {}: {}\n             {}\n",
            "a dry run plans",
        ];
        let mut seen = 0;
        let mut missing = Vec::new();
        for file in ["ab", "mod", "plan", "save", "size", "trials", "walk"] {
            let src = std::fs::read_to_string(format!("{core}app/prove/{file}.rs")).unwrap();
            for (before, text) in literals(&src) {
                let elsewhere = [
                    "OprobeError",
                    "ErrorCode",
                    "hint",
                    "context",
                    "info(",
                    "warn(",
                    "fail!",
                    "start_why",
                    "doc",
                    "assert",
                    "expect(",
                    "#[",
                    "dim(",
                    "bold(",
                ];
                if text.split(' ').count() < 4
                    || !text.starts_with(|c: char| {
                        c.is_alphabetic() || c == '{' || c == '-' || c == '`'
                    })
                    || elsewhere.iter().any(|w| before.contains(w))
                    || parts.contains(&text.as_str())
                {
                    continue;
                }
                let text = text
                    .replace("{FAILS_MORE}", "trade-off: with the change, ")
                    .replace("{METHOD_NOTE}", "the A/B order of the pairs is")
                    .replace("{ELSEWHERE}", "this environment's numbers: ")
                    .replace("{COST}", "cost: ")
                    .replace("{than}", "before")
                    // What only some proofs add: with it, a sentence of its own.
                    .replace("{retries}", "")
                    .replace("{more_pairs}", "");
                seen += 1;
                if !has_chinese(&text) {
                    missing.push(format!("{file}.rs: {text}"));
                }
            }
        }
        assert!(seen > 45, "{seen}");
        assert!(
            missing.is_empty(),
            "no Chinese for:\n{}",
            missing.join("\n")
        );
    }

    /// Whole, as a proof writes them: every part of a compound one is in Chinese.
    #[test]
    fn a_compound_reason_is_translated_in_each_part() {
        for (en, want) in [
            (
                "p99 997 ms → 146 ms, goodput unchanged; retry −420 ms, server +2 ms per operation",
                "p99 997 ms → 146 ms，有效吞吐 不变；每个操作 重试退避 −420 ms，服务端 +2 ms",
            ),
            (
                "time per unit of work 80 ms → 60 ms, p99 not settled (1 s → 2 s), but 1.20 % of its operations fail (0.10 % did): a trade-off, yours to choose",
                "单次业务耗时 80 ms → 60 ms，p99 未定（1 s → 2 s），但1.20 % 的操作失败（之前是 0.10 %）：有得有失，由你选择",
            ),
            (
                "goodput 900 → 905 ops/s, p99 +1.0 %: within the noise",
                "有效吞吐 900 → 905 ops/s，p99 +1.0 %：在噪声范围内",
            ),
            (
                "the A trials run the run's own operator, but the run's slowest operations took up to 9 s and a trial ends at 3 s: its p99 (5 s) shows there only as ≥ 3 s; its errors (1.00 %, 4 of them when their retries ran out) came after operations a trial cuts first, so the A trials show 0.00 %; a longer --trial shows them, at the cost of slower trials",
                "A 组试验用的就是这次运行的 Operator，但运行中最慢的操作长达 9 s，而一次试验在 3 s 时结束：它的 p99（5 s）在试验中只显示为 ≥ 3 s；它的错误（1.00 %，其中 4 个是重试用尽）出现在试验先截断的操作之后，因此 A 组试验显示 0.00 %；用更长的 --trial 可以看到它们，代价是试验更慢",
            ),
        ] {
            assert_eq!(zh(en), want);
        }
    }
}
