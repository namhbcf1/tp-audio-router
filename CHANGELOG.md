# Changelog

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
