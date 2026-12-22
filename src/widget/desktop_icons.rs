//! Windows 原生桌面图标位置管理器（基于官方 Shell COM `IShellWindows` / `IFolderView`）。
//!
//! 不移动任何磁盘文件、不做跨进程内存注入，天然支持“此电脑”、“回收站”、快捷方式、文件与文件夹。

use std::collections::HashSet;
use std::ffi::c_void;

use windows::core::{w, Interface, PCWSTR, VARIANT};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, IServiceProvider, CLSCTX_LOCAL_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::Common::{
    ITEMIDLIST, STRRET, STRRET_CSTR, STRRET_OFFSET, STRRET_WSTR,
};
use windows::Win32::UI::Shell::{
    IFolderView, IFolderView2, IShellBrowser, IShellFolder, IShellView, IShellWindows,
    ShellWindows, FWF_AUTOARRANGE, FWF_NOICONS, FWF_SNAPTOGRID, SHGDN_FORPARSING,
    SID_STopLevelBrowser, SVGIO_ALLVIEW, SVSI_POSITIONITEM, SWC_DESKTOP, SWFO_NEEDDISPATCH,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, WindowFromPoint};

/// 分组框内图标排列安全内边距（预留 Windows 桌面选中高亮框的左右与顶部外扩空间）。
pub const FENCE_PAD_X: i32 = 24;
pub const FENCE_PAD_TOP: i32 = 12;

/// RAII 包装的桌面图标 PIDL，离开作用域自动释放。
pub struct OwnedPidl(*mut ITEMIDLIST);

impl Drop for OwnedPidl {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CoTaskMemFree(Some(self.0 as *const c_void));
            }
        }
    }
}

/// 拖动分组框前捕获的框内原生桌面图标快照（PIDL + 初始客户区坐标）。
pub struct DesktopIconSnapshot {
    view: Option<IFolderView>,
    listview: HWND,
    icon_sz: i32,
    items: Vec<(OwnedPidl, POINT)>,
}

impl DesktopIconSnapshot {
    pub fn empty() -> Self {
        Self {
            view: None,
            listview: HWND(std::ptr::null_mut()),
            icon_sz: 48,
            items: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// 将快照内已捕获的全部图标按统一网格重排到目标分组框内（防止缩放时丢失归属）。
    pub fn arrange_in_fence(&self, target_fence: RECT, header_h: i32) -> usize {
        let Some(fv) = &self.view else {
            return 0;
        };
        if self.items.is_empty() {
            return 0;
        }
        let spacing = unsafe { query_grid_spacing(fv, self.icon_sz) };
        let pad_x = FENCE_PAD_X;
        let pad_top = header_h + FENCE_PAD_TOP;
        let inner_w = (target_fence.right - target_fence.left - pad_x * 2).max(spacing.x);
        let cols = (inner_w / spacing.x).max(1);
        let max_x = (target_fence.right - self.icon_sz - pad_x).max(target_fence.left + pad_x);

        unsafe {
            disable_grid_locks(fv);
            let mut ordered: Vec<(usize, POINT)> = Vec::with_capacity(self.items.len());
            for (i, (_, base_client)) in self.items.iter().enumerate() {
                let mut sp = *base_client;
                if !self.listview.0.is_null() {
                    let _ = ClientToScreen(self.listview, &mut sp);
                }
                ordered.push((i, sp));
            }
            let row_band = (spacing.y / 2).max(24);
            ordered.sort_by_key(|&(_, pt)| ((pt.y - target_fence.top) / row_band, pt.x));

            let pidls: Vec<*const ITEMIDLIST> = ordered
                .iter()
                .map(|&(i, _)| self.items[i].0 .0 as *const ITEMIDLIST)
                .collect();
            let mut new_pts = Vec::with_capacity(ordered.len());
            for idx in 0..ordered.len() {
                let col = (idx as i32) % cols;
                let row = (idx as i32) / cols;
                let mut pt = POINT {
                    x: (target_fence.left + pad_x + col * spacing.x).min(max_x),
                    y: target_fence.top + pad_top + row * spacing.y,
                };
                if !self.listview.0.is_null() {
                    let _ = ScreenToClient(self.listview, &mut pt);
                }
                new_pts.push(pt);
            }
            let _ = fv.SelectAndPositionItems(
                pidls.len() as u32,
                pidls.as_ptr(),
                Some(new_pts.as_ptr()),
                SVSI_POSITIONITEM.0 as u32,
            );
            ordered.len()
        }
    }

    /// 将捕获到的框内图标按 `(dx, dy)` 同步平移，并约束在目标分组框内容安全区内。
    pub fn apply_delta(&self, dx: i32, dy: i32, target_fence: RECT, header_h: i32) {
        let Some(fv) = &self.view else {
            return;
        };
        if self.items.is_empty() {
            return;
        }
        let min_x = target_fence.left + FENCE_PAD_X;
        let max_x = (target_fence.right - self.icon_sz - FENCE_PAD_X).max(min_x);
        let min_y = target_fence.top + header_h + FENCE_PAD_TOP;
        let max_y = (target_fence.bottom - self.icon_sz - 36).max(min_y);
        unsafe {
            disable_grid_locks(fv);
            let pidls: Vec<*const ITEMIDLIST> =
                self.items.iter().map(|(p, _)| p.0 as *const ITEMIDLIST).collect();
            let pts: Vec<POINT> = self
                .items
                .iter()
                .map(|(_, base)| {
                    let mut pt = POINT {
                        x: base.x + dx,
                        y: base.y + dy,
                    };
                    if !self.listview.0.is_null() {
                        let _ = ClientToScreen(self.listview, &mut pt);
                        pt.x = pt.x.clamp(min_x, max_x);
                        pt.y = pt.y.clamp(min_y, max_y);
                        let _ = ScreenToClient(self.listview, &mut pt);
                    }
                    pt
                })
                .collect();
            let _ = fv.SelectAndPositionItems(
                pidls.len() as u32,
                pidls.as_ptr(),
                Some(pts.as_ptr()),
                SVSI_POSITIONITEM.0 as u32,
            );
        }
    }
}

/// 查找桌面 `SysListView32`（`FolderView`）窗口句柄，用于屏幕坐标 ↔ 列表客户区坐标换算。
fn find_desktop_listview() -> Option<HWND> {
    let owner = crate::win::find_desktop_icons_owner()?;
    unsafe {
        let defview = FindWindowExW(owner, None, w!("SHELLDLL_DefView"), PCWSTR::null()).ok()?;
        FindWindowExW(defview, None, w!("SysListView32"), PCWSTR::null()).ok()
    }
}

/// 通过官方 `IShellWindows` COM 接口连接到桌面 `IFolderView`。
fn connect_desktop_view() -> Option<(IFolderView, HWND)> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let sw: IShellWindows =
            CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER).ok()?;
        let empty = VARIANT::default();
        let mut hwnd_i32 = 0i32;
        let disp = sw
            .FindWindowSW(
                &empty,
                &empty,
                SWC_DESKTOP,
                &mut hwnd_i32,
                SWFO_NEEDDISPATCH,
            )
            .ok()?;
        let sp: IServiceProvider = disp.cast().ok()?;
        let browser: IShellBrowser = sp.QueryService(&SID_STopLevelBrowser).ok()?;
        let shell_view: IShellView = browser.QueryActiveShellView().ok()?;
        let fv: IFolderView = shell_view.cast().ok()?;
        let listview = find_desktop_listview()?;
        Some((fv, listview))
    }
}

/// 查询当前桌面图标网格间距（用于缩放最小高度计算与盒内网格排列保持一致）。
unsafe fn query_grid_spacing(fv: &IFolderView, icon_sz: i32) -> POINT {
    let mut spacing = POINT {
        x: icon_sz + 32,
        y: icon_sz + 40,
    };
    if fv.GetSpacing(&mut spacing).is_ok() {
        spacing.x = spacing.x.clamp(icon_sz + 24, 120);
        spacing.y = spacing.y.clamp(icon_sz + 32, 120);
    }
    spacing
}

/// 获取桌面图标网格间距（供分组框拖拽缩放时实时计算最小安全高度）。
pub fn fence_grid_spacing() -> POINT {
    let icon_sz = crate::win::desktop_icon_size();
    if let Some((fv, _)) = connect_desktop_view() {
        unsafe { query_grid_spacing(&fv, icon_sz) }
    } else {
        POINT {
            x: icon_sz + 32,
            y: icon_sz + 40,
        }
    }
}

/// 关闭桌面“自动排列图标”与“将图标与网格对齐”标志，确保图标按像素精确落位在分组框内。
unsafe fn disable_grid_locks(fv: &IFolderView) {
    if let Ok(fv2) = fv.cast::<IFolderView2>() {
        let mask = (FWF_AUTOARRANGE.0 | FWF_SNAPTOGRID.0) as u32;
        let _ = fv2.SetCurrentFolderFlags(mask, 0);
    }
}

/// 预先解除桌面自动排列与全局网格吸附（启动或初始化分组框时调用）。
pub fn ensure_free_icon_layout() {
    if let Some((fv, _)) = connect_desktop_view() {
        unsafe {
            disable_grid_locks(&fv);
        }
    }
}

/// 为单个桌面图标判定唯一归属的分组框索引，避免重叠区域被多个分组框重复计数。
///
/// 按图标与标题文字的视觉中心判定是否落在分组框内容区（标题栏以下）。
fn owner_fence_for_point(
    screen_pt: POINT,
    fences: &[(usize, RECT)],
    header_h: i32,
    icon_sz: i32,
) -> Option<usize> {
    let cx = screen_pt.x + icon_sz / 2;
    let cy = screen_pt.y + icon_sz / 2 + 12;
    for &(idx, r) in fences {
        let body_top = (r.top + header_h).min(r.bottom);
        if cx >= r.left && cx < r.right && cy >= body_top && cy < r.bottom {
            return Some(idx);
        }
    }
    None
}

/// 从桌面 `IShellFolder` 读取图标的唯一 Shell Parsing Name（兼容文件、`.lnk`、此电脑、回收站）。
unsafe fn pidl_parsing_name(folder: &IShellFolder, pidl: *const ITEMIDLIST) -> Option<String> {
    let mut strret = STRRET::default();
    folder
        .GetDisplayNameOf(pidl, SHGDN_FORPARSING, &mut strret)
        .ok()?;
    let ty = strret.uType;
    if ty == STRRET_WSTR.0 as u32 {
        let ptr = strret.Anonymous.pOleStr;
        if ptr.0.is_null() {
            return None;
        }
        let s = ptr.to_string().ok();
        CoTaskMemFree(Some(ptr.0 as *const c_void));
        s.filter(|v| !v.is_empty())
    } else if ty == STRRET_CSTR.0 as u32 {
        let buf = &strret.Anonymous.cStr;
        let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let s = String::from_utf8_lossy(&buf[..len]).into_owned();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    } else if ty == STRRET_OFFSET.0 as u32 {
        let base = (pidl as *const u8).add(strret.Anonymous.uOffset as usize);
        let mut len = 0usize;
        while len < 512 && *base.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(base, len);
        let s = String::from_utf8_lossy(slice).into_owned();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    } else {
        None
    }
}

/// 捕获归属于 `target_index` 分组框的全部原生桌面图标（含此电脑/回收站）。
///
/// 若 `known_names` 非空，除了当前坐标落在框内的图标外，还会一并捕获已在记录中且未被其他分组框占用的图标。
pub fn capture_items_in_fence(
    target_index: usize,
    fences: &[(usize, RECT)],
    header_h: i32,
    known_names: &[String],
) -> DesktopIconSnapshot {
    let Some((fv, listview)) = connect_desktop_view() else {
        return DesktopIconSnapshot::empty();
    };
    let icon_sz = crate::win::desktop_icon_size();
    let known: HashSet<&str> = known_names.iter().map(String::as_str).collect();
    let mut items = Vec::new();
    unsafe {
        disable_grid_locks(&fv);
        let folder = fv.GetFolder::<IShellFolder>().ok();
        let count = fv.ItemCount(SVGIO_ALLVIEW).unwrap_or(0);
        for i in 0..count {
            let Ok(pidl) = fv.Item(i) else {
                continue;
            };
            if pidl.is_null() {
                continue;
            }
            let owned = OwnedPidl(pidl);
            let Ok(client_pt) = fv.GetItemPosition(owned.0 as *const ITEMIDLIST) else {
                continue;
            };
            let mut screen_pt = client_pt;
            let _ = ClientToScreen(listview, &mut screen_pt);
            let owner = owner_fence_for_point(screen_pt, fences, header_h, icon_sz);
            let matched = if owner == Some(target_index) {
                true
            } else if owner.is_none() && !known.is_empty() {
                folder
                    .as_ref()
                    .and_then(|f| pidl_parsing_name(f, owned.0 as *const ITEMIDLIST))
                    .map(|n| known.contains(n.as_str()))
                    .unwrap_or(false)
            } else {
                false
            };
            if matched {
                items.push((owned, client_pt));
            }
        }
    }
    DesktopIconSnapshot {
        view: Some(fv),
        listview,
        icon_sz,
        items,
    }
}

/// 将归属于 `target_index` 分组框的原生桌面图标按盒内统一网格排列到标题栏下方，
/// 返回 `(框内图标数, 框内图标稳定解析名列表)`。
///
/// 若所有图标已在目标网格槽位（误差 <= 2px），则跳过写入避免反复刷新闪烁。
pub fn arrange_items_in_fence(
    target_index: usize,
    fences: &[(usize, RECT)],
    header_h: i32,
) -> (usize, Vec<String>) {
    let Some(&(_, screen_rect)) = fences.iter().find(|&&(idx, _)| idx == target_index) else {
        return (0, Vec::new());
    };
    let Some((fv, listview)) = connect_desktop_view() else {
        return (0, Vec::new());
    };
    let icon_sz = crate::win::desktop_icon_size();

    unsafe {
        disable_grid_locks(&fv);

        let spacing = query_grid_spacing(&fv, icon_sz);
        let folder = fv.GetFolder::<IShellFolder>().ok();

        let count = fv.ItemCount(SVGIO_ALLVIEW).unwrap_or(0);
        let mut inside: Vec<(OwnedPidl, POINT, POINT, Option<String>)> = Vec::new();
        for i in 0..count {
            let Ok(pidl) = fv.Item(i) else {
                continue;
            };
            if pidl.is_null() {
                continue;
            }
            let owned = OwnedPidl(pidl);
            let Ok(client_pt) = fv.GetItemPosition(owned.0 as *const ITEMIDLIST) else {
                continue;
            };
            let mut screen_pt = client_pt;
            let _ = ClientToScreen(listview, &mut screen_pt);
            if owner_fence_for_point(screen_pt, fences, header_h, icon_sz) == Some(target_index) {
                let name = folder
                    .as_ref()
                    .and_then(|f| pidl_parsing_name(f, owned.0 as *const ITEMIDLIST));
                inside.push((owned, client_pt, screen_pt, name));
            }
        }

        if inside.is_empty() {
            return (0, Vec::new());
        }

        // 按行优先顺序稳定排序，保持用户大致摆放次序
        let row_band = (spacing.y / 2).max(24);
        inside.sort_by_key(|(_, _, pt, _)| ((pt.y - screen_rect.top) / row_band, pt.x));

        let pad_x = FENCE_PAD_X;
        let pad_top = header_h + FENCE_PAD_TOP;
        let inner_w = (screen_rect.right - screen_rect.left - pad_x * 2).max(spacing.x);
        let cols = (inner_w / spacing.x).max(1);
        let max_x = (screen_rect.right - icon_sz - pad_x).max(screen_rect.left + pad_x);

        let pidls: Vec<*const ITEMIDLIST> =
            inside.iter().map(|(p, _, _, _)| p.0 as *const ITEMIDLIST).collect();
        let mut new_pts = Vec::with_capacity(inside.len());
        let mut need_apply = false;
        for (idx, (_, cur_client, _, _)) in inside.iter().enumerate() {
            let col = (idx as i32) % cols;
            let row = (idx as i32) / cols;
            let mut pt = POINT {
                x: (screen_rect.left + pad_x + col * spacing.x).min(max_x),
                y: screen_rect.top + pad_top + row * spacing.y,
            };
            let _ = ScreenToClient(listview, &mut pt);
            if (cur_client.x - pt.x).abs() > 2 || (cur_client.y - pt.y).abs() > 2 {
                need_apply = true;
            }
            new_pts.push(pt);
        }

        if need_apply {
            let _ = fv.SelectAndPositionItems(
                pidls.len() as u32,
                pidls.as_ptr(),
                Some(new_pts.as_ptr()),
                SVSI_POSITIONITEM.0 as u32,
            );
        }
        let names: Vec<String> = inside.iter().filter_map(|(_, _, _, n)| n.clone()).collect();
        (inside.len(), names)
    }
}

/// 后台维护线程调用：一次连接桌面视图，批量整理所有展开分组框内图标，
/// 并把折叠分组框的图标继续停靠到屏外。返回每个展开分组框的 `(索引, 图标数, 解析名列表)`。
///
/// 相比逐个分组框各自连接 Shell COM 扫描全部桌面图标，这里只枚举一次、只读一次位置，
/// 把跨进程 COM 调用量从「分组数 × 图标数」降为「图标数」。
pub fn sync_fences_batch(
    fences: &[(usize, RECT)],
    collapsed: &[(usize, Vec<String>)],
    header_h: i32,
) -> Vec<(usize, usize, Vec<String>)> {
    let Some((fv, listview)) = connect_desktop_view() else {
        return Vec::new();
    };
    let icon_sz = crate::win::desktop_icon_size();
    let collapsed_ids: HashSet<usize> = collapsed.iter().map(|(i, _)| *i).collect();
    let expanded: Vec<(usize, RECT)> = fences
        .iter()
        .copied()
        .filter(|(i, _)| !collapsed_ids.contains(i))
        .collect();

    unsafe {
        disable_grid_locks(&fv);
        let spacing = query_grid_spacing(&fv, icon_sz);
        let Ok(folder) = fv.GetFolder::<IShellFolder>() else {
            return Vec::new();
        };
        let count = fv.ItemCount(SVGIO_ALLVIEW).unwrap_or(0);
        let mut items: Vec<(OwnedPidl, POINT, POINT, Option<String>)> =
            Vec::with_capacity(count.max(0) as usize);
        for i in 0..count {
            let Ok(pidl) = fv.Item(i) else {
                continue;
            };
            if pidl.is_null() {
                continue;
            }
            let owned = OwnedPidl(pidl);
            let Ok(client_pt) = fv.GetItemPosition(owned.0 as *const ITEMIDLIST) else {
                continue;
            };
            let mut screen_pt = client_pt;
            let _ = ClientToScreen(listview, &mut screen_pt);
            let name = pidl_parsing_name(&folder, owned.0 as *const ITEMIDLIST);
            items.push((owned, client_pt, screen_pt, name));
        }

        // 1) 折叠分组：把记录在案的图标停靠到虚拟屏外
        if !collapsed.is_empty() {
            let mut targets: HashSet<&str> = HashSet::new();
            for (_, names) in collapsed {
                for n in names {
                    targets.insert(n.as_str());
                }
            }
            if !targets.is_empty() {
                let monitors = crate::win::enumerate_monitors();
                let (vx, vy, _, _) = crate::win::virtual_screen_rect_from_monitors(&monitors);
                let matched: Vec<usize> = items
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, (_, _, sp, name))| {
                        let n = name.as_deref()?;
                        if !targets.contains(n) {
                            return None;
                        }
                        if sp.x < vx - 400 && sp.y < vy - 400 {
                            return None;
                        }
                        Some(idx)
                    })
                    .collect();
                if !matched.is_empty() {
                    let pidls: Vec<*const ITEMIDLIST> = matched
                        .iter()
                        .map(|&i| items[i].0 .0 as *const ITEMIDLIST)
                        .collect();
                    let mut pts = Vec::with_capacity(matched.len());
                    for idx in 0..matched.len() {
                        let mut pt = POINT {
                            x: vx - 4800 - (idx as i32 % 16) * 24,
                            y: vy - 4800 - (idx as i32 / 16) * 24,
                        };
                        let _ = ScreenToClient(listview, &mut pt);
                        pts.push(pt);
                    }
                    let _ = fv.SelectAndPositionItems(
                        pidls.len() as u32,
                        pidls.as_ptr(),
                        Some(pts.as_ptr()),
                        SVSI_POSITIONITEM.0 as u32,
                    );
                }
            }
        }

        // 2) 展开分组：按唯一归属分拣、按行优先网格排位，仅在位置偏离时写回
        let mut out = Vec::with_capacity(expanded.len());
        for &(fence_idx, screen_rect) in &expanded {
            let mut inside: Vec<usize> = Vec::new();
            for (idx, (_, _, sp, _)) in items.iter().enumerate() {
                if owner_fence_for_point(*sp, fences, header_h, icon_sz) == Some(fence_idx) {
                    inside.push(idx);
                }
            }
            if inside.is_empty() {
                out.push((fence_idx, 0, Vec::new()));
                continue;
            }
            let row_band = (spacing.y / 2).max(24);
            inside.sort_by_key(|&i| {
                let p = items[i].2;
                ((p.y - screen_rect.top) / row_band, p.x)
            });
            let pad_x = FENCE_PAD_X;
            let pad_top = header_h + FENCE_PAD_TOP;
            let inner_w = (screen_rect.right - screen_rect.left - pad_x * 2).max(spacing.x);
            let cols = (inner_w / spacing.x).max(1);
            let max_x = (screen_rect.right - icon_sz - pad_x).max(screen_rect.left + pad_x);
            let pidls: Vec<*const ITEMIDLIST> = inside
                .iter()
                .map(|&i| items[i].0 .0 as *const ITEMIDLIST)
                .collect();
            let mut new_pts = Vec::with_capacity(inside.len());
            let mut need_apply = false;
            for (slot, &i) in inside.iter().enumerate() {
                let col = (slot as i32) % cols;
                let row = (slot as i32) / cols;
                let mut pt = POINT {
                    x: (screen_rect.left + pad_x + col * spacing.x).min(max_x),
                    y: screen_rect.top + pad_top + row * spacing.y,
                };
                let _ = ScreenToClient(listview, &mut pt);
                if (items[i].1.x - pt.x).abs() > 2 || (items[i].1.y - pt.y).abs() > 2 {
                    need_apply = true;
                }
                new_pts.push(pt);
            }
            if need_apply {
                let _ = fv.SelectAndPositionItems(
                    pidls.len() as u32,
                    pidls.as_ptr(),
                    Some(new_pts.as_ptr()),
                    SVSI_POSITIONITEM.0 as u32,
                );
            }
            let names: Vec<String> = inside
                .iter()
                .filter_map(|&i| items[i].3.clone())
                .collect();
            out.push((fence_idx, inside.len(), names));
        }
        out
    }
}

/// 将指定解析名对应的桌面图标安全停靠到虚拟屏外（分组框卷起时隐藏组内图标）。
/// 已停靠在屏外的图标不会重复移动，便于定时巡检在刷新桌面后仅把漏回桌面的图标拉回屏外。
pub fn park_items_offscreen(names: &[String]) -> usize {
    if names.is_empty() {
        return 0;
    }
    let Some((fv, listview)) = connect_desktop_view() else {
        return 0;
    };
    let targets: HashSet<&str> = names.iter().map(String::as_str).collect();
    let monitors = crate::win::enumerate_monitors();
    let (vx, vy, _, _) = crate::win::virtual_screen_rect_from_monitors(&monitors);

    unsafe {
        let Ok(folder) = fv.GetFolder::<IShellFolder>() else {
            return 0;
        };
        let count = fv.ItemCount(SVGIO_ALLVIEW).unwrap_or(0);
        let mut matched: Vec<OwnedPidl> = Vec::new();
        for i in 0..count {
            let Ok(pidl) = fv.Item(i) else {
                continue;
            };
            if pidl.is_null() {
                continue;
            }
            let owned = OwnedPidl(pidl);
            if let Some(name) = pidl_parsing_name(&folder, owned.0 as *const ITEMIDLIST) {
                if targets.contains(name.as_str()) {
                    if let Ok(mut sp) = fv.GetItemPosition(owned.0 as *const ITEMIDLIST) {
                        let _ = ClientToScreen(listview, &mut sp);
                        if sp.x < vx - 400 && sp.y < vy - 400 {
                            continue;
                        }
                    }
                    matched.push(owned);
                }
            }
        }
        if matched.is_empty() {
            return 0;
        }
        disable_grid_locks(&fv);
        let pidls: Vec<*const ITEMIDLIST> =
            matched.iter().map(|p| p.0 as *const ITEMIDLIST).collect();
        let mut pts = Vec::with_capacity(matched.len());
        for idx in 0..matched.len() {
            let mut pt = POINT {
                x: vx - 4800 - (idx as i32 % 16) * 24,
                y: vy - 4800 - (idx as i32 / 16) * 24,
            };
            let _ = ScreenToClient(listview, &mut pt);
            pts.push(pt);
        }
        let _ = fv.SelectAndPositionItems(
            pidls.len() as u32,
            pidls.as_ptr(),
            Some(pts.as_ptr()),
            SVSI_POSITIONITEM.0 as u32,
        );
        matched.len()
    }
}

/// 按记录的解析名召回图标并按统一网格排入目标分组框（展开分组、重启恢复或删除分组前调用）。
pub fn recall_items_to_fence(names: &[String], target_fence: RECT, header_h: i32) -> usize {
    if names.is_empty() {
        return 0;
    }
    let Some((fv, listview)) = connect_desktop_view() else {
        return 0;
    };
    let icon_sz = crate::win::desktop_icon_size();
    let order: std::collections::HashMap<&str, usize> = names
        .iter()
        .enumerate()
        .map(|(idx, s)| (s.as_str(), idx))
        .collect();

    unsafe {
        disable_grid_locks(&fv);
        let spacing = query_grid_spacing(&fv, icon_sz);
        let Ok(folder) = fv.GetFolder::<IShellFolder>() else {
            return 0;
        };
        let count = fv.ItemCount(SVGIO_ALLVIEW).unwrap_or(0);
        let mut found: Vec<(usize, OwnedPidl)> = Vec::new();
        for i in 0..count {
            let Ok(pidl) = fv.Item(i) else {
                continue;
            };
            if pidl.is_null() {
                continue;
            }
            let owned = OwnedPidl(pidl);
            if let Some(name) = pidl_parsing_name(&folder, owned.0 as *const ITEMIDLIST) {
                if let Some(&ord) = order.get(name.as_str()) {
                    found.push((ord, owned));
                }
            }
        }
        if found.is_empty() {
            return 0;
        }
        found.sort_by_key(|&(ord, _)| ord);

        let pad_x = FENCE_PAD_X;
        let pad_top = header_h + FENCE_PAD_TOP;
        let inner_w = (target_fence.right - target_fence.left - pad_x * 2).max(spacing.x);
        let cols = (inner_w / spacing.x).max(1);
        let max_x = (target_fence.right - icon_sz - pad_x).max(target_fence.left + pad_x);

        let pidls: Vec<*const ITEMIDLIST> =
            found.iter().map(|(_, p)| p.0 as *const ITEMIDLIST).collect();
        let mut pts = Vec::with_capacity(found.len());
        for idx in 0..found.len() {
            let col = (idx as i32) % cols;
            let row = (idx as i32) / cols;
            let mut pt = POINT {
                x: (target_fence.left + pad_x + col * spacing.x).min(max_x),
                y: target_fence.top + pad_top + row * spacing.y,
            };
            let _ = ScreenToClient(listview, &mut pt);
            pts.push(pt);
        }
        let _ = fv.SelectAndPositionItems(
            pidls.len() as u32,
            pidls.as_ptr(),
            Some(pts.as_ptr()),
            SVSI_POSITIONITEM.0 as u32,
        );
        found.len()
    }
}

/// 兜底恢复所有停靠在虚拟屏外（卷起暂存）的桌面图标到主屏可见区（程序退出时调用）。
pub fn restore_offscreen_items() -> usize {
    let Some((fv, listview)) = connect_desktop_view() else {
        return 0;
    };
    let icon_sz = crate::win::desktop_icon_size();
    let monitors = crate::win::enumerate_monitors();
    let (vx, vy, vw, vh) = crate::win::virtual_screen_rect_from_monitors(&monitors);
    let v_right = vx + vw;
    let v_bottom = vy + vh;

    unsafe {
        disable_grid_locks(&fv);
        let spacing = query_grid_spacing(&fv, icon_sz);
        let count = fv.ItemCount(SVGIO_ALLVIEW).unwrap_or(0);
        let mut offscreen: Vec<OwnedPidl> = Vec::new();
        for i in 0..count {
            let Ok(pidl) = fv.Item(i) else {
                continue;
            };
            if pidl.is_null() {
                continue;
            }
            let owned = OwnedPidl(pidl);
            let Ok(client_pt) = fv.GetItemPosition(owned.0 as *const ITEMIDLIST) else {
                continue;
            };
            let mut screen_pt = client_pt;
            let _ = ClientToScreen(listview, &mut screen_pt);
            if screen_pt.x < vx - 400
                || screen_pt.y < vy - 400
                || screen_pt.x > v_right + 400
                || screen_pt.y > v_bottom + 400
            {
                offscreen.push(owned);
            }
        }
        if offscreen.is_empty() {
            return 0;
        }
        let pidls: Vec<*const ITEMIDLIST> =
            offscreen.iter().map(|p| p.0 as *const ITEMIDLIST).collect();
        let mut pts = Vec::with_capacity(offscreen.len());
        for idx in 0..offscreen.len() {
            let col = (idx as i32) % 8;
            let row = (idx as i32) / 8;
            let mut pt = POINT {
                x: 40 + col * spacing.x,
                y: 40 + row * spacing.y,
            };
            let _ = ScreenToClient(listview, &mut pt);
            pts.push(pt);
        }
        let _ = fv.SelectAndPositionItems(
            pidls.len() as u32,
            pidls.as_ptr(),
            Some(pts.as_ptr()),
            SVSI_POSITIONITEM.0 as u32,
        );
        offscreen.len()
    }
}

/// 切换 Windows 桌面原生图标整体可见性（通过 `FWF_NOICONS` 实现双击桌面快速隐藏）。
pub fn set_desktop_icons_visible(visible: bool) {
    if let Some((fv, _)) = connect_desktop_view() {
        unsafe {
            if let Ok(fv2) = fv.cast::<IFolderView2>() {
                let mask = FWF_NOICONS.0 as u32;
                let flags = if visible { 0 } else { mask };
                let _ = fv2.SetCurrentFolderFlags(mask, flags);
            }
        }
    }
}

/// 查询当前 Windows 桌面原生图标是否可见。
pub fn is_desktop_icons_visible() -> bool {
    let Some((fv, _)) = connect_desktop_view() else {
        return true;
    };
    unsafe {
        if let Ok(fv2) = fv.cast::<IFolderView2>() {
            if let Ok(flags) = fv2.GetCurrentFolderFlags() {
                return (flags & (FWF_NOICONS.0 as u32)) == 0;
            }
        }
    }
    true
}

/// 判断指定屏幕坐标是否落在桌面空白处（命中桌面图标层且未点中任何桌面图标或小部件）。
pub fn is_point_on_desktop_blank(screen_pt: POINT) -> bool {
    let Some(owner) = crate::win::find_desktop_icons_owner() else {
        return false;
    };
    let (defview, listview) = unsafe {
        let Ok(dv) = FindWindowExW(owner, None, w!("SHELLDLL_DefView"), PCWSTR::null()) else {
            return false;
        };
        let lv = FindWindowExW(dv, None, w!("SysListView32"), PCWSTR::null()).ok();
        (dv, lv)
    };
    let hit = unsafe { WindowFromPoint(screen_pt) };
    let on_desktop = hit == defview || listview.map(|lv| hit == lv).unwrap_or(false) || hit == owner;
    if !on_desktop {
        return false;
    }

    // 若桌面图标当前已被隐藏，点在桌面上即视为点击空白处（方便再次双击恢复）
    if !is_desktop_icons_visible() {
        return true;
    }

    let Some((fv, lv)) = connect_desktop_view() else {
        return false;
    };
    let icon_sz = crate::win::desktop_icon_size();
    let hit_w = icon_sz + 28;
    let hit_h = icon_sz + 44;
    unsafe {
        let count = fv.ItemCount(SVGIO_ALLVIEW).unwrap_or(0);
        for i in 0..count {
            let Ok(pidl) = fv.Item(i) else {
                continue;
            };
            if pidl.is_null() {
                continue;
            }
            let owned = OwnedPidl(pidl);
            let Ok(client_pt) = fv.GetItemPosition(owned.0 as *const ITEMIDLIST) else {
                continue;
            };
            let mut sp = client_pt;
            let _ = ClientToScreen(lv, &mut sp);
            if screen_pt.x >= sp.x - 8
                && screen_pt.x <= sp.x + hit_w
                && screen_pt.y >= sp.y - 4
                && screen_pt.y <= sp.y + hit_h
            {
                return false;
            }
        }
    }
    true
}
