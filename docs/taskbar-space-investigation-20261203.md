# 任务栏瞬时重叠：参考实现与修复记录

日期：2026-12-03。适用于传统任务栏的水平、靠近通知区域布局。

## 查阅的公开实现

- TrafficMonitor，`TrafficMonitor/ClassicalTaskbarDlg.cpp`：
  https://github.com/zhongyang219/TrafficMonitor/blob/master/TrafficMonitor/ClassicalTaskbarDlg.cpp
  `InitTaskbarWnd` 区分外层 `ReBarWindow32` / `WorkerW` 与内部 `MSTaskSwWClass` / `MSTaskListWClass`。
  `AdjustTaskbarWndPos` 调整内部任务按钮区域，为组件腾出宽度；`ResetTaskbarPos` 在关闭时恢复。
  本地查阅文件 SHA-256：`bd8c0ea1ce6e8c757264ce38ee3477bf247ad09127a4d258db9a8b96dc8db22f`。
- TrafficMonitor，`TrafficMonitor/Win11TaskbarDlg.cpp`：
  https://github.com/zhongyang219/TrafficMonitor/blob/master/TrafficMonitor/Win11TaskbarDlg.cpp
  Windows 11 使用不同适配器，根据通知区域、开始按钮等边界定位组件；未沿用传统任务列表缩窄方式。
  本地查阅文件 SHA-256：`952999ad931d50c83d9241cbbf374b0ba2aea4833f9e7f9f01741b73ced0ea8e`。
  查阅时仓库目录页面的 currentOid 为 `930f17533d6098989ebad62f210aa97d75ef174b`；以上哈希记录实际读取内容。
- CSDeskBand README：
  https://github.com/dsafa/CSDeskBand/blob/master/README.md
  演示通过注册 DeskBand 工具栏并声明 `MinHorizontalSize` 承载组件。
  这是另一条让任务栏宿主管理工具栏的路线，需要 COM 工具栏及注册部署；本次沿用 BatteryHub 现有独立 EXE 和跨版本适配结构。
- 微软 `SetWindowRgn` 文档：
  https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setwindowrgn
  窗口区域限制系统能够显示的绘制范围；区域以窗口左上角为原点。
  设置成功后系统取得传入 HRGN 的所有权，因此程序保留的是另一个独立副本。

以上源码用于比较结构，没有直接复制外部实现。尚无可核验的汽水音乐任务栏组件源码，不能将其实际实现认定为上述任一种。

## 已确认的本地缺陷

上一包把包含任务按钮的外层容器作为缩窄目标。Explorer 随后布局会再次扩宽它，且 BatteryHub 使用进程外 WinEvent 和异步消息响应，修复发生在变化之后。

上一轮测试只在调用 `protect_native_widgets` 后验证几何位置，漏掉了 Explorer 已扩宽、程序还未处理消息的间隔。测试通过并不能排除用户观察到的一瞬间重叠。

## 本次实现

1. 仅在识别到传统任务栏内部任务按钮窗口时启用此适配，使用实际父窗口坐标缩窄内部 viewport，保留外层容器尺寸。
2. 在显示组件前为任务按钮窗口设置持续窗口区域，使其在 Explorer 临时扩宽时仍不能画入已经保留的组件空间；随后再按布局事件更新按钮宽度。
3. 以仍然可见的所有右侧组件中最靠左的边界保护空间，支持电量和传感器共用任务栏。目标位置扩展时也先保留新区域。
4. 保留原有区域形状；组件变窄后归还宽度，全部隐藏后和正常退出时恢复。后续由其他组件修改的区域不在清理时被覆盖。
5. 原生按钮适配有效时，不用旧 UI Automation 的按钮末端重复阻塞右侧占位。Windows 11 XAML 继续使用现有探测路径。
6. 已有样式状态与临时压缩分离、位图/尺寸/目的地合并提交和 X87 协议修改继续保留。
7. 每个有效的原生任务栏占位配套一个无界面恢复实例，通过匿名管道保存原始区域与过渡前后的状态。主实例异常结束、管道关闭时，恢复实例核验目标窗口所属进程和区域所有权，恢复占位后退出。正常退出同样归还空间；无需额外安装程序或持久化恢复文件。任务管理器可能显示同名的恢复实例。

## 验证范围

原生离屏窗口测试包含 Explorer 连续改变容器与任务列表尺寸、异步修复前的区域保护、原有区域带孔、组件缩窄与释放、Explorer 新布局的恢复以及其他区域所有者。跨进程恢复测试在不执行主实例清理的情况下关闭管道，检查独立恢复进程是否归还实际窗口区域与宽度。

本次验证：任务栏程序 68 项通过；1 个仅供辅助进程调用的测试入口按设计标记 ignored，跨进程测试会显式调用该入口。探测模块 13 项通过。`scripts/test-native-recovery.ps1` 另外对实际 release EXE 的 `--restore-taskbar-space` 入口执行测试，确认关闭写入管道后，独立实例将合成任务列表宽度从 600 恢复到 820，并清除占位区域；该测试不访问真实 Explorer。

这是 Win32 区域与布局接口回归验证，不等同于真实 Explorer/第三方美化组件的逐帧桌面实测。当前执行桌面不能访问用户的 `Shell_TrayWnd`。实际展开/收起托盘仍需使用本次构建确认，尤其是第三方组件也重置任务列表区域的情况。
