#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
Multi Mockup Tool for PhotoCraft (Chuyển đổi từ Z_Multi_Mockup-SL.jsx)
---------------------------------------------------------------------
Công cụ tạo Mockup hàng loạt cho PhotoCraft:
- Quét các file Template PSD (áo, cốc, tranh...)
- Quét các file Design PNG/JPG
- Tự động thay thế Smart Object và xuất ảnh Save For Web JPEG
- Có thể xuất ra file script PhotoCraft (.json) để chạy qua Menu File > Scripts > Browse...
- Hoặc chạy trực tiếp qua photocraft-cli
"""

import os
import sys
import json
import glob
import argparse
from pathlib import Path

# Các định dạng file hỗ trợ
TEMPLATE_EXTS = {".psd", ".psb", ".pcraft"}
DESIGN_EXTS = {".png", ".jpg", ".jpeg", ".webp", ".tif", ".tiff"}

def find_files(folder, extensions):
    """Tìm tất cả các file có đuôi mở rộng hợp lệ trong thư mục."""
    folder = Path(folder)
    if not folder.exists() or not folder.is_dir():
        return []
    files = []
    for item in sorted(folder.iterdir()):
        if item.is_file() and item.suffix.lower() in extensions:
            files.append(item)
    return files

def generate_photocraft_script(templates_dir, designs_dir, output_dir, quality=60, smart_layer_name=None):
    """
    Sinh danh sách lệnh chuẩn PhotoCraft (.json) để thực hiện Multi Mockup.
    Cấu trúc thư mục đầu ra giống bản gốc SL 2021:
    {output_dir}/{design_stem}/{template_stem} {design_stem}.jpeg
    """
    templates = find_files(templates_dir, TEMPLATE_EXTS)
    designs = find_files(designs_dir, DESIGN_EXTS)

    if not templates:
        raise ValueError(f"Không tìm thấy file PSD Template nào trong thư mục: {templates_dir}")
    if not designs:
        raise ValueError(f"Không tìm thấy file PNG/JPG Design nào trong thư mục: {designs_dir}")

    output_path = Path(output_dir).resolve()
    steps = []

    # Lặp qua từng template PSD
    for tpl in templates:
        tpl_resolved = str(tpl.resolve()).replace("\\", "/")
        tpl_stem = tpl.stem

        # Lặp qua từng file design
        for dsg in designs:
            dsg_resolved = str(dsg.resolve()).replace("\\", "/")
            dsg_stem = dsg.stem

            # Thư mục con đầu ra theo tên design: Output/{design_stem}
            sub_out_dir = output_path / dsg_stem
            out_file = sub_out_dir / f"{tpl_stem} {dsg_stem}.jpeg"
            out_file_str = str(out_file).replace("\\", "/")

            # Bước 1: Mở file Template PSD
            steps.append(["file.open", {"path": tpl_resolved}])

            # Bước 2: Thay thế nội dung Smart Object bằng file thiết kế
            replace_params = {"path": dsg_resolved}
            if smart_layer_name:
                replace_params["layer"] = smart_layer_name
            steps.append(["layer.smartObjects.replaceContents", replace_params])

            # Bước 3: Xuất ảnh Save For Web JPEG
            steps.append([
                "file.export.saveForWebLegacy",
                {
                    "path": out_file_str,
                    "format": "jpeg",
                    "quality": int(quality)
                }
            ])

            # Bước 4: Đóng file template (không lưu đè)
            steps.append(["file.close", {"save": False}])

    return steps, len(templates), len(designs)

def run_gui():
    """Khởi chạy giao diện đồ họa Tkinter (không cần cài thêm thư viện ngoài)."""
    try:
        import tkinter as tk
        from tkinter import filedialog, messagebox, ttk
    except ImportError:
        print("Lỗi: Tkinter không khả dụng trên hệ thống. Hãy sử dụng chế độ dòng lệnh (CLI).")
        sys.exit(1)

    root = tk.Tk()
    root.title("PhotoCraft - Multi Mockup Generator (SL 2021 Port)")
    root.geometry("620x540")
    root.resizable(False, False)

    # Style
    style = ttk.Style(root)
    try:
        style.theme_use('clam')
    except Exception:
        pass

    # Variables
    tpl_dir_var = tk.StringVar()
    dsg_dir_var = tk.StringVar()
    out_dir_var = tk.StringVar()
    quality_var = tk.IntVar(value=60)
    layer_name_var = tk.StringVar(value="")
    status_var = tk.StringVar(value="Sẵn sàng")

    def browse_tpl():
        d = filedialog.askdirectory(title="1. Chọn thư mục chứa file PSD Template")
        if d:
            tpl_dir_var.set(d)

    def browse_dsg():
        d = filedialog.askdirectory(title="2. Chọn thư mục chứa file PNG Design")
        if d:
            dsg_dir_var.set(d)

    def browse_out():
        d = filedialog.askdirectory(title="3. Chọn thư mục lưu ảnh xuất ra (Export)")
        if d:
            out_dir_var.set(d)

    def export_json_script():
        t = tpl_dir_var.get().strip()
        d = dsg_dir_var.get().strip()
        o = out_dir_var.get().strip()

        if not t or not os.path.isdir(t):
            messagebox.showwarning("Cảnh báo", "Vui lòng chọn thư mục PSD Template hợp lệ!")
            return
        if not d or not os.path.isdir(d):
            messagebox.showwarning("Cảnh báo", "Vui lòng chọn thư mục PNG Design hợp lệ!")
            return
        if not o:
            messagebox.showwarning("Cảnh báo", "Vui lòng chọn thư mục Export!")
            return

        os.makedirs(o, exist_ok=True)
        save_path = filedialog.asksaveasfilename(
            title="Lưu file Script PhotoCraft",
            defaultextension=".json",
            filetypes=[("PhotoCraft Script JSON", "*.json"), ("All Files", "*.*")],
            initialfile="multi_mockup_script.json",
            initialdir=o
        )
        if not save_path:
            return

        try:
            smart_layer = layer_name_var.get().strip() or None
            steps, n_t, n_d = generate_photocraft_script(t, d, o, quality_var.get(), smart_layer)
            with open(save_path, "w", encoding="utf-8") as f:
                json.dump(steps, f, indent=2, ensure_ascii=False)

            msg = (
                f"Đã tạo file script thành công!\n\n"
                f"- Số Template PSD: {n_t}\n"
                f"- Số Design: {n_d}\n"
                f"- Tổng số mockup sẽ xuất: {n_t * n_d}\n\n"
                f"File script đã lưu tại:\n{save_path}\n\n"
                f"Cách chạy: Mở PhotoCraft -> Vào menu 'File' -> 'Scripts' -> 'Browse...' -> Chọn file script vừa tạo."
            )
            status_var.set(f"Đã tạo script ({n_t * n_d} mockups)")
            messagebox.showinfo("Thành công", msg)
        except Exception as e:
            messagebox.showerror("Lỗi", str(e))

    # --- UI Layout ---
    padding_opts = {'padx': 15, 'pady': 6}

    header = tk.Label(root, text="PhotoCraft Multi Mockup (SL 2021)", font=("Segoe UI", 14, "bold"), fg="#1e88e5")
    header.pack(pady=12)

    # Panel 1: Templates
    frame1 = ttk.LabelFrame(root, text=" 1. Thư mục chứa File PSD Template ", padding=10)
    frame1.pack(fill="x", **padding_opts)
    ttk.Entry(frame1, textvariable=tpl_dir_var, width=52).pack(side="left", padx=5)
    ttk.Button(frame1, text="Browse...", command=browse_tpl).pack(side="right")

    # Panel 2: Designs
    frame2 = ttk.LabelFrame(root, text=" 2. Thư mục chứa File PNG/JPG Design ", padding=10)
    frame2.pack(fill="x", **padding_opts)
    ttk.Entry(frame2, textvariable=dsg_dir_var, width=52).pack(side="left", padx=5)
    ttk.Button(frame2, text="Browse...", command=browse_dsg).pack(side="right")

    # Panel 3: Export
    frame3 = ttk.LabelFrame(root, text=" 3. Thư mục lưu kết quả xuất ảnh (Export) ", padding=10)
    frame3.pack(fill="x", **padding_opts)
    ttk.Entry(frame3, textvariable=out_dir_var, width=52).pack(side="left", padx=5)
    ttk.Button(frame3, text="Browse...", command=browse_out).pack(side="right")

    # Panel 4: Options
    frame4 = ttk.LabelFrame(root, text=" Tùy chọn xuất ảnh ", padding=10)
    frame4.pack(fill="x", **padding_opts)

    row_opt = ttk.Frame(frame4)
    row_opt.pack(fill="x")

    ttk.Label(row_opt, text="Chất lượng JPEG (Quality 1-100):").pack(side="left", padx=5)
    ttk.Spinbox(row_opt, from_=10, to=100, textvariable=quality_var, width=6).pack(side="left", padx=5)

    ttk.Label(row_opt, text="Tên Smart Layer (để trống nếu auto):").pack(side="left", padx=(20, 5))
    ttk.Entry(row_opt, textvariable=layer_name_var, width=15).pack(side="left", padx=5)

    # Panel 5: Actions
    action_frame = ttk.Frame(root)
    action_frame.pack(fill="x", padx=15, pady=15)

    btn_create = tk.Button(
        action_frame,
        text="👉 Lẹt Gâu: Tạo File Script PhotoCraft (.json)",
        font=("Segoe UI", 11, "bold"),
        bg="#007acc",
        fg="white",
        activebackground="#005999",
        activeforeground="white",
        command=export_json_script,
        height=2
    )
    btn_create.pack(fill="x")

    lbl_guide = tk.Label(
        root,
        text="Sau khi tạo file .json, mở PhotoCraft > File > Scripts > Browse... để chạy tự động!",
        font=("Segoe UI", 9, "italic"),
        fg="#666666"
    )
    lbl_guide.pack(pady=4)

    # Status Bar
    status_bar = ttk.Label(root, textvariable=status_var, relief="sunken", anchor="w", padding=4)
    status_bar.pack(side="bottom", fill="x")

    root.mainloop()

def main():
    parser = argparse.ArgumentParser(description="Multi Mockup Tool for PhotoCraft")
    parser.add_argument("--templates", "-t", help="Thư mục PSD Template")
    parser.add_argument("--designs", "-d", help="Thư mục PNG Design")
    parser.add_argument("--output", "-o", help="Thư mục xuất ảnh (Export)")
    parser.add_argument("--quality", "-q", type=int, default=60, help="Chất lượng ảnh JPEG Save For Web (1-100)")
    parser.add_argument("--layer", "-l", default=None, help="Tên layer Smart Object (tùy chọn)")
    parser.add_argument("--save-script", "-s", help="Đường dẫn lưu file script .json")

    args = parser.parse_args()

    # Nếu không truyền tham số CLI thì mở giao diện đồ họa GUI
    if not args.templates and not args.designs and not args.output:
        run_gui()
        return

    if not args.templates or not args.designs or not args.output:
        print("Lỗi: Cần cung cấp đủ --templates, --designs và --output khi chạy bằng dòng lệnh.")
        sys.exit(1)

    steps, n_t, n_d = generate_photocraft_script(
        args.templates, args.designs, args.output, args.quality, args.layer
    )

    out_script = args.save_script or os.path.join(args.output, "multi_mockup_script.json")
    os.makedirs(os.path.dirname(os.path.abspath(out_script)), exist_ok=True)
    with open(out_script, "w", encoding="utf-8") as f:
        json.dump(steps, f, indent=2, ensure_ascii=False)

    print(f"Đã tạo thành công script PhotoCraft: {out_script}")
    print(f"- Templates: {n_t}")
    print(f"- Designs: {n_d}")
    print(f"- Tổng số mockups: {n_t * n_d}")
    print("\nCách chạy trong PhotoCraft: Mở PhotoCraft -> File -> Scripts -> Browse... -> Chọn file trên.")

if __name__ == "__main__":
    main()
