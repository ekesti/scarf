# rustbridge

Zero-CGO (`CGO_ENABLED=0`), strongly typed **Rust ↔ `purego`** FFI bridge designed for [Etch](../etch) and standalone Go/Rust projects across Linux, macOS, and Windows (amd64 / arm64).

## 核心特性（Phase 0–2 已实现并验证）

- **单源 Schema 与编译期/运行期 ABI 锁死**：`rb-macros` 与 `rb-gen` 共用 `rb-schema` 解析同一份 `#[rb_macros::bridge]` 模块并计算 FNV-1a 64 位 `SCHEMA_HASH`；加载动态库时首步校验 `(protocol_version, schema_hash)`，并为每个 `#[rb_pod]` 生成运行期 `unsafe.Sizeof` / `unsafe.Alignof` / `unsafe.Offsetof` 布局合约测试。
- **全 `uintptr` 寄存器 ABI（零反射、热路径零分配）**：所有导出符号走 `purego.SyscallN` + 池化 `CallFrame`，彻底规避 `SyscallN` 混传浮点与平台 struct 按值传递差异。实测 Linux x86_64 标量调用 **~67 ns/op，0 B/op，0 allocs/op**。
- **双轨数据通道**：
  - **Track A（Zero-Copy）**：`#[rb_pod]`（`#[repr(C)]` + Go `structs.HostLayout`）切片借用、`&mut [u8]` / `&mut [Pod]` 调用方提供缓冲（配套 `rb.Scratch.WriteWithRetry`）、`OwnedBytes` 零拷贝 Rust 堆视图（`Close()` + `runtime.AddCleanup` 兜底）。
  - **Track B（Compact Wire）**：紧凑小端二进制编码，支持 `#[rb_record]`、`#[rb_enum]`（含 unit / tuple / struct 变体及 `errors.As` 类型化错误）、`Option<T>`、`Vec<T>`、`String`、`Result<T, E>`。
- **并发安全对象句柄（`#[rb_object]`）**：Rust 侧基于 `Arc<T>`，Go 侧用读写锁保护 `Borrow`/`Close` 无 use-after-close 竞态。
- **单槽全局回调蹦床（`#[rb_callback]`）**：整个进程仅占用 **1 个 `purego.NewCallback` 槽位**；支持同步借用 `&dyn Trait`、跨 OS 线程转移所有权 `Box<dyn Trait>`（Rust `Drop` 自动通知 Go 清理）、256B 栈快路径 + 任意大返回透明 drain（不重入回调）、Go 回调 panic 安全回传。
- **`context.Context` 驱动异步（`#[rb_export(async)]`）**：Rust 后台线程执行并配合 `CancelToken` 响应 Go `ctx.Done()` 协作取消，不阻塞 Go OS 线程；中途取消时自动回收已产出的 `OwnedBytes` / `ObjectHandle` 无泄漏。
- **跨平台加载与完整性校验**：`LoadOptions` 支持显式路径、环境变量、搜索目录、可执行文件同级与 macOS `.app/Contents/Frameworks`、SHA-256 校验与可选 `Embedded` 内容哈希缓存解压。

## 目录结构

```text
rustbridge/
├── flake.nix                  # 独立 Nix devShell（go_1_27 + rustc/cargo/rustfmt/clippy，CGO_ENABLED=0）
├── FEASIBILITY_AND_ROADMAP.md # 可行性调研、PureABI-v1 设计与 Phase 0–3 路线图
├── rust/
│   ├── rb-abi/                # 零外部依赖 Rust 运行时：Wire、RbBuf、OwnedBytes、Handle、单槽回调与 CancelToken
│   ├── rb-schema/             # 单一事实来源：syn AST 解析、校验与规范化 SCHEMA_HASH
│   ├── rb-macros/             # #[rb_macros::bridge] 过程宏
│   ├── rb-gen/                # Go 绑定与 *_abi_test.go 生成 CLI
│   └── examples/demo/         # 覆盖全特性的端到端 cdylib 示例
└── go/
    ├── runtime/               # 纯 Go 运行时（CGO_ENABLED=0，支持 linux/darwin/windows）
    └── demo/                  # 由 rb-gen 生成的 Go 绑定、ABI 合约测试与全量行为/压力/基准测试
```

## 快速验证

```sh
nix develop --command sh -c '
  set -e
  cd rust
  cargo test
  cargo build --release
  ./target/release/rb-gen --input examples/demo/src/lib.rs --out ../go/demo --pkg demo --lib demo
  cd ../go
  RUSTBRIDGE_TEST_LIB="$(realpath ../rust/target/release/libdemo.so)" CGO_ENABLED=0 go test -v -bench=BenchmarkDemo -benchmem ./...
'
```
