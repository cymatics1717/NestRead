**简体中文** | [English](CHANGES.en.md)

## 0.3.0

* 重写：界面与后端由 Qt 6 C++/QML 全量迁移至 Rust + Slint（仓库拆为双子项目：`qt/`（C++/Qt）与 `rust/`（Rust + Slint））。桌面（Linux/Windows/macOS）、Android、WebAssembly 同一代码库；Android arm64 真机验证通过（PHK110/Android 16），Wasm 构建与启动路径验证通过。
* 分页：自研 cosmic-text 行级分页与光栅化渲染（替换 QTextDocument 测量切片），只渲染当前一屏；支持表格按行拆分、图片缩放、脚注锚点与链接区域。
* 编码：改用 encoding_rs，新增 Shift-JIS / EUC-JP / EUC-KR 章节支持（旧版仅 GBK/Big5）。
* 保留行为：多 rendition 选择（含自动记忆与浏览器切换）、浏览器预览（目录侧边栏/书库浮窗/字体缩放/版本轮询自动刷新）、书库扫描、阅读位置与设置持久化、同一套快捷键与手势。
* 关于页面：Rust 版改用 pulldown-cmark 按 GFM 解析 `CHANGES.md` 并渲染 Markdown（标题/粗体/列表/表格行/任务标记/链接，链接可点开系统浏览器），缺字符号（☐☑☒☾⛶−）替换为等价 ASCII 写法避免豆腐块。Linux 桌面改用客户端装饰（无系统标题栏，自绘页眉即标题栏），避免系统标题栏中文字形缺失显示方框。
* 界面（双实现，仿 Foliate）：统一暖纸/墨色配色与强调色；布局改为 Foliate 式阅读器外壳——页眉左侧目录、居中书名、右侧夜间与菜单（菜单含书库、浏览器预览、全屏、版本、字号、关于），页脚只保留 ‹、可拖动的整书进度滑块与 ›（拖动预览、释放跳章）；页眉/页脚可隐藏（中央点按切换，桌面 5 秒无操作自动隐藏，鼠标活动或点击保留区恢复；栏位保留布局高度，隐藏不触发重分页）；正文最大行宽 920px 居中；目录/书库抽屉改为无斑马纹、无行边框的圆角悬停行；弹窗统一圆角表面色。
* 修复（Rust 版）：打开含斜体/等宽排版的章节时 cosmic-text 因没有匹配的字体 face 而 panic（`no default font found`），旧行为会让忙碌遮罩永久残留（界面卡死），或在意外的线程上把界面重启成空页（表现为应用退出）。现在通用字体族只指向实际加载的字体、Android 补充加载等宽与斜体系统字体、字体库没有斜体 face 时把斜体降级为常规样式；解析/分页工作线程的 panic 也会被捕获，清理 busy 并提示「本章排版失败」而不是卡死。
* 进度条：拖动阅读进度条时实时快速翻页——拖动中每 150ms 追逐手指（同章内真实翻叶、跨章加载并滑入新页），释放后落到最终位置；拖动期间隐藏忙碌遮罩以保证连续预览。
* 目录：长目录标题改为最多 3 行自动换行（超出省略），不再单行截断；书库文件名仍保持单行。
* 翻页：翻叶动画由 500ms 缩短为 300ms，并支持打断（动画中再次翻页会立即继续下一页，快速连续翻页不丢输入，双实现）。
* 同步修复（Qt 版）：书库切换目录后忙碌遮罩永久残留的假死（改为解析/切片/扫描三路 busy 标记派生）、目录侧边栏构建移至解析线程（大书换书不再卡 GUI 线程）；Qt Android 已在真机回归（选目录扫描、开书）。Rust 版同步包含选择器线程模型与三路 busy。
* 已知差距：翻页动画为近似；iOS 验证、桌面拖放打开待补（见 README）。Windows/macOS/Android 启动与打开书已实测（Android 为 PHK110 真机：VIEW 打开、SAF 选择文件/文件夹、翻页、抽屉、夜间模式）。


## 历史版本（Qt 时期，0.2.0 及更早）

> 以下条目记录 0.3.0 之前 Qt 实现（`qt/` 子项目）的变更。双实现共享本变更日志，条目标注所属实现。

## 0.2.0

* 性能：解压/解析/书库扫描移到工作线程，重复打开命中缓存；样式注入改为字节级插入（不再逐页 DOM 解析）。
* 跨平台：删除所有硬编码的 `C:/ebook` 开发机路径；新增 Android 部署设置。
* 存储：EPUB 改为懒解压内存虚拟层（条目索引 + 按需解压 + LRU 缓存），不再写磁盘缓存目录；图片经 `epub://` 资源提供器/网络拦截器供给，多平台一致且无落盘权限要求。
* 移动端：窄屏触控布局（大按钮、边缘点击翻页、中央点击切换工具栏）、删除无限呼吸动画、`FileDialog` 打开文件。
* 修复：EPUB3 nav 按 `properties="nav"` 解析、EPUB2 按 `spine@toc` 解析 NCX（旧代码按 id="ncx" 猜测并有 `if(true||...)` 死分支）；HTTP 预览改为单个缺省处理器（不再写死 5 层路径且可拦截路径穿越）；空书脊/空版本不再崩溃；翻页到首尾不再取模绕回。
* 体验：记住上一本书与每本书的阅读章节、字号与深色模式；底部工具栏显示章节与页码；打开/解析失败弹窗提示。
* 超长章节分页：按真实视口宽度与字号测量切块，只渲染当前一屏（C++ 后台切片，含图片缩放、表格/长段落再切分与锚点页映射），不再把整章渲染为一张巨型纹理；改字号/旋转/缩放窗口自动重分页并保持位置。
* WebAssembly：内置中文字体回退（此前系统无 CJK 字体，中文显示为方框）；书籍改为一次性读入内存后解析/分页，修复工作线程重开 `weblocalfile:` 文件时的 `invalid handle` 崩溃；启用 Asyncify 以便在浏览器中读取所选文件；本地预览服务在该平台自动禁用。
* 编码：章节与目录/元数据按声明解码，新增 GBK 与 Big5（简/繁）支持，此前此类书籍中文为乱码。
* 关于弹窗：修复三端横向溢出裁切与 Android 横屏内容为空（ScrollView/TextEdit 宽度绑定与弹窗按页面高度缩放的问题），改为视口宽度换行、按窗口尺寸自适应、打开时回到顶部，新增应用名/版本页眉与「确定」按钮，链接颜色在浅色弹窗上可读。
* 阅读手势：新增水平滑动翻页（触控与鼠标拖拽，竖向滑动不误触、点按翻页与链接点击不受影响）；顶栏与底栏在移动端收薄（状态栏条 32dp、页脚 44dp、页眉 46dp，均另加安全区让距）。
* Android：正式包名 `com.nestwhile.nestread` 与应用图标、固定 min/target SDK（28/36）；修复窗口未全屏、紧凑页脚溢出（A−/A+ 不可达）与工具栏对比度、`☾/⛶` 字形方框、返回键在抽屉打开时误退出、状态栏图标白底不可见；书库文件夹选择改用 `selectedFolder`（此前选 Download 也扫不到书），`content://` 书籍（选择器/打开方式）后台拷贝至私有缓存阅读，文件管理器「打开方式」可直接打开 EPUB。已在 Android 16 真机验证完整阅读流程。

## 0.1版本的功能
[GFM]风格的check list,☐☒☑

* [ ] ☑支持EPUB 2.0和EPUB 3.0格式的目录解析.
* [ ] ☑支持[Qt HTTP Server].每个页面提供本地浏览器的预览.
* [ ] ☑支持有多个rendition的EPUB格式[multiple-rendition].
* [ ] ☑支持Windows/Linux/macOS平台,轻量级,无额外的浏览器内核.
* [x] ☒~~支持PDF, mobi/azw3~~

---
* [ ] ☑UI: 翻页效果,动画过渡, 支持鼠标交互.键盘交互
* [ ] ☑UI: 页面背景,呼吸灯效果
* [x] ☒UI: ~~图片的自适应~~


## 问题整理
---
- Qt的Text组件对RichText的支持是html4. 所以HTML5里的svg的tag是不支持的
- 对于体积较大的书籍全部解压可能速度较慢, 对此，可考虑将对打开的指定章节文件进行解析加载，也可以预加载相邻的章节，
这样可以大幅度提高阅读器的打开体验。[ref-urls]
---

## 附加内容

### EPUB 3电子书资源
样例文件,[epub3-samples]

### Qt的文本渲染功能
---------------------------------------

- Qt的富文本支持,HTML4的子集,[Text.RichText]
- Qt的markdown功能,CommonMark+GitHub,[Text.MarkdownText]


[multiple-rendition]: https://www.w3.org/TR/epub-multi-rend-11/#container
[epub3-samples]: https://idpf.github.io/epub3-samples/30/samples.html
[1]: https://www.qt.io
[Text.RichText]: https://doc.qt.io/qt-6/richtext-html-subset.html
[Text.MarkdownText]: https://doc.qt.io/qt-6/qml-qtquick-text.html#textFormat-prop
[GFM]: https://github.github.com/gfm/#task-list-items-extension-
[ref-urls]: https://tech.qimao.com/qian-xi-epub-ge-shi-ji-jie-xi-she-ji/
[Qt HTTP Server]: https://www.qt.io/blog/2019/02/01/qhttpserver-routing-api
