//! The workbench and production layout tests render these same nine turns.

/// Each step selects the last visible exchange. A window resize reflows
/// complete messages at that anchor instead of scrolling to a different one.
pub const HISTORY: &[(&str, &str, &[&str])] = &[
    (
        "",
        "这次构建卡在哪里？",
        &["编译已经结束，失败的是 context::pinned。它在读取测试数据时找不到文件。"],
    ),
    (
        "long_2",
        "只跑这条测试试试。",
        &["单独跑了 20 次，都通过了。失败只出现在整组并行运行时。"],
    ),
    (
        "long_3",
        "最近有人改过这段代码吗？",
        &["最近一次修改在测试数据的清理逻辑里。用例结束后，会删除整个临时目录。"],
    ),
    (
        "long_4",
        "检查一下哪些测试共用了目录。",
        &[
            "context::pinned 和 context::compact 都从 fixtures.rs 取路径，拿到的是同一个目录。",
            "我把清理操作和读取操作的时间记到了同一份日志里。",
        ],
    ),
    (
        "long_5",
        "日志里能看出先后顺序吗？",
        &["能。compact 删掉目录后，pinned 才开始读取文件。两次操作只隔了 3 毫秒。"],
    ),
    (
        "long_6",
        "那直接改成串行呢？",
        &["串行能避开这次冲突，但整组测试都会变慢。给每个用例分配独立目录，就能保留并行。"],
    ),
    (
        "long_7",
        "那就用独立目录。只改测试相关的代码。",
        &[
            "我先检查一下其他用例有没有依赖固定路径。",
            "改好了。fixtures.rs 分配独立目录，tests.rs 在用例结束时清理它。",
        ],
    ),
    (
        "long_8",
        "保持并行，先把这两个用例连续跑 20 轮，再跑一遍完整的库测试。",
        &["20 轮都没再失败，48 个库测试也全部通过。"],
    ),
    (
        "long",
        "我想在本地复查，怎么只跑这两个用例？",
        &["在仓库根目录运行这条命令。"],
    ),
];
