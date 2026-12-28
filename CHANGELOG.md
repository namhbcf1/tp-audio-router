# Changelog

## v1.3.1 — 2026-12-28

- Đổi bước chỉnh âm lượng **Mic / LAN** từ 10% xuống **5%** cho mịn hơn (dải vẫn 0–200%). Các thay đổi khác giữ nguyên như v1.3.0.

## v1.3.0 — 2026-12-28

- **Chỉnh âm lượng Mic và LAN riêng cho từng phiên P1/P2/P3:** thay một ô gain chung bằng 2 dòng điều khiển rõ ràng: hàng **Mic** (chip bật/tắt Mic + nút − / % / +) và hàng **LAN** (chip bật/tắt LAN + nút − / % / +). Mỗi bước 10%, dải 0–200%, áp dụng trực tiếp vào mixer ngay khi bấm, lưu vào `config.json` khi bấm **Lưu**.
- `RouterConfig` thêm `profile_mic_gain: [f32; 3]` (mặc định 1.0); `profile_gain` tiếp tục là âm lượng LAN của từng phiên (tương thích cấu hình cũ). `SharedDsp` cập nhật live `profile_mic_gain_bits`; mixer dùng `profile_mic_gain` cho nhánh Mic thay vì cố định 1.0.
- Báo cáo lỗi Cloudflare gửi kèm `profile_mic_gain`. Test: `cargo test --lib` 27 pass, 0 fail, 2 ignored.

## v1.2.0 — 2026-12-27

- **Nút "Báo lỗi"** trên header (cụm `[Chưa lưu] [Báo lỗi] [Khởi động lại] [Lưu]`, id `btn-report-error`): gửi nền lên worker Cloudflare dùng chung `https://lanstream-logs.bangachieu2.workers.dev/api/ingest` (role `tp-audio-router`, app_version, host, status + events), footer hiện `Đang gửi báo lỗi...` / `Đã gửi báo lỗi lên Cloudflare (HTTP 200).` / `Gửi báo lỗi thất bại: <lý do>`.
- Payload gồm trạng thái lỗi hiện tại (bind/receiver/mic/status_msg), cấu hình âm thanh, phiên bản Windows; event `ReportButton` (ERROR kèm lỗi đầu tiên theo thứ tự bind → receiver → mic, hoặc INFO nếu không có lỗi) + `BindError`/`ReceiverError`/`MicError`/`StatusMessage`. Không có token/bí mật. Giới hạn 256 KiB.
- Module mới `src/error_report.rs` (payload builder + WinHTTP POST + 14 unit test, 1 test live `#[ignore]` đã chạy thật: POST 886 byte → HTTP 200 `{"ok":true,...,"inserted":1}`). `cargo test --lib`: 27 pass, 0 fail, 2 ignored. Đã test click thật trong app: footer chuyển xanh "Đã gửi báo lỗi lên Cloudflare (HTTP 200).".

## v1.0.0 — 2026-12-27

Bản phát hành công khai đầu tiên của TP Audio Router: tách thành repo riêng (`namhbcf1/tp-audio-router`), có CI phát hành và tự động cập nhật trong ứng dụng.

### Giao diện
- Giao diện GPUI Kit 1.1.0 (dark, tiếng Việt, tối giản): Mic, Giọng nói, 3 phiên, footer trạng thái.
- Footer hiển thị phiên bản thật từ `Cargo.toml` (`v1.0.0 · Kiểm tra cập nhật`) thay cho chuỗi cứng `v0.3`.

### Xử lý âm thanh
- Voice chain broadcast: HPF → lọc tiếng bàn phím → noise gate → EQ Warm/Bright → gain → leveler/compressor → limiter.
- Preset lọc ồn, tông giọng, noise gate, nén giọng, "Chỉ giọng nói" (VAD) và gain mic.
- Mixer 3 phiên: mic đã xử lý + PCM LANStream theo slot, cổng localhost 47611–47613, đồng hồ đo và trạng thái kết nối từng phiên.

### Cấu hình
- Thiết lập riêng từng phiên (bật/tắt Mic, LAN, gain) áp dụng trực tiếp vào mixer; lưu bằng nút **Lưu** vào `%APPDATA%\TPAudioRouter\config.json`.

### Tự động cập nhật
- Kiểm tra GitHub Releases (`latest.json`, fallback GitHub API) ở nền sau khi khởi động, không chặn UI.
- Nút `Cập nhật lên vX` ở footer → tải bằng WinHTTP, xác minh kích thước + header MZ + SHA-256 → helper PowerShell ẩn thay exe đang chạy, khởi động lại và dọn `pending.exe`.
- Kiểm tra thủ công bằng cách bấm `v1.0.0 · Kiểm tra cập nhật`; khi đã mới nhất/offline thì giữ im lặng, không làm phiền.

### Phát hành & CI
- Workflow GitHub Actions (`windows-latest`) chạy `cargo test --lib`, build release và phát hành `tp-audio-router.exe`, `latest.json`, `SHA256SUMS.txt`.
- Thêm `README.md`, `CHANGELOG.md`, `LICENSE` (MIT), `.gitignore`.
