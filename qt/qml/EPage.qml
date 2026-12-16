import QtCore
import QtQuick
import QtQuick.Controls
import QtQuick.Dialogs
import QtQuick.Layouts

Page {
    id: page

    // Phones/portrait windows get touch-sized controls and a narrower TOC.
    readonly property bool compact: width <= 640
    // Real window size (from the Page, whose Window is the ApplicationWindow;
    // a Popup's own Window.window is itself and must not size it).
    readonly property real winW: Window.window ? Window.window.width : width
    readonly property real winH: Window.window ? Window.window.height : height
    readonly property int pad: compact ? 14 : 28
    readonly property color bgColor: settings.dark ? "#202124" : "#fff8f0"
    readonly property color fgColor: settings.dark ? "#e8e8e8" : "#222222"

    property int currentPage: 1 // visual page inside the current chapter
    property int pageCount: 1
    property var pages: [] // screen-height HTML fragments from the C++ slicer
    property var anchorMap: ({}) // fragment id -> page index
    property string chapterName: ""
    property bool jumpToLast: false
    property bool suppressRenditionPicker: false
    property string renditionAutoPath: "" // book path already auto-resolved once
    property bool flipping: false
    property int flipDir: 1 // +1: next page (hinge right), -1: previous (hinge left)
    property string pendingAnchor: ""
    property bool chromeVisible: true // auto-hidden centre-tap bars, compact only
    property string aboutText: ""

    title: backEnd.bookTitle

    Settings {
        id: settings
        category: "reader"
        property string lastBook: ""
        property string lastFolder: ""
        property string positions: "{}"
        // 20px on a ~800dp desktop window is ~40 chars/line; on a ~350dp
        // phone it would be ~12. Start phones smaller (user-adjustable,
        // and the choice is persisted from the first run onwards).
        property int fontSize: (Qt.platform.os === "android" || Qt.platform.os === "ios") ? 17 : 20
        property bool dark: false
        property string renditionChoices: "{}"
    }

    background: Rectangle { color: page.bgColor }

    // Remember reading position per book (Settings survives restarts).
    function positionsMap() {
        try { return JSON.parse(settings.positions || "{}"); } catch (e) { return ({}); }
    }
    function toLocal(p) {
        p = String(p);
        return p.startsWith("file://") ? decodeURIComponent(p.slice(7)) : p;
    }
    function decodeFrag(s) {
        try { return decodeURIComponent(s); } catch (e) { return s; }
    }
    function savedChapter(p) {
        const m = positionsMap();
        const v = m[toLocal(p)];
        return v === undefined ? 0 : v;
    }
    function rememberChapter() {
        if (!backEnd.bookPath)
            return;
        const m = positionsMap();
        m[backEnd.bookPath] = backEnd.currentChapter;
        const keys = Object.keys(m);
        if (keys.length > 100)
            delete m[keys[0]];
        settings.positions = JSON.stringify(m);
        settings.lastBook = backEnd.bookPath;
    }
    function savedRendition(path) {
        try {
            const m = JSON.parse(settings.renditionChoices || "{}");
            const v = m[toLocal(path)];
            return v === undefined ? -1 : v;
        } catch (e) { return -1; }
    }
    function rememberRenditionChoice(index) {
        if (!backEnd.bookPath)
            return;
        let m = {};
        try { m = JSON.parse(settings.renditionChoices || "{}"); } catch (e) { m = {}; }
        m[backEnd.bookPath] = index;
        const keys = Object.keys(m);
        if (keys.length > 100)
            delete m[keys[0]];
        settings.renditionChoices = JSON.stringify(m);
    }
    function openBook(path) {
        if (!path)
            return;
        backEnd.openBook(String(path), savedChapter(path));
    }
    function nextPage() {
        if (page.flipping)
            return;
        if (page.currentPage < page.pageCount) {
            page.startFlip(page.currentPage + 1, 1);
        } else if (backEnd.currentChapter + 1 < backEnd.chapterCount) {
            backEnd.forward();
        }
    }
    function previousPage() {
        if (page.flipping)
            return;
        if (page.currentPage > 1) {
            page.startFlip(page.currentPage - 1, -1);
        } else if (backEnd.currentChapter > 0) {
            page.jumpToLast = true;
            backEnd.backward();
        }
    }
    // 3D leaf flip: the outgoing page rotates around its side edge
    // (flipLayer) while the destination page is revealed underneath.
    // In the second half of the rotation the leaf is mirrored outside the
    // container and clipped away, so its back face is never seen.
    function startFlip(destPage, dir) {
        if (page.flipping || page.pages.length === 0)
            return;
        if (destPage < 1 || destPage > page.pageCount || destPage === page.currentPage)
            return;
        page.flipDir = dir;
        frontText.text = page.pages[page.currentPage - 1];
        frontText.baseUrl = bookText.baseUrl;
        flipLayer.flipAngle = 0;
        page.flipping = true;
        flipAnim.from = 0;
        flipAnim.to = dir > 0 ? -180 : 180;
        page.currentPage = destPage; // underlying page switches immediately
        flipAnim.restart();
    }
    function finishFlip() {
        if (!page.flipping)
            return;
        page.flipping = false;
        flipAnim.stop();
        flipLayer.flipAngle = 0;
    }
    function updatePageText() {
        if (page.pages.length === 0) {
            if (bookText.text !== "")
                bookText.text = "";
            return;
        }
        const idx = Math.max(0, Math.min(page.currentPage - 1, page.pages.length - 1));
        if (bookText.text !== page.pages[idx])
            bookText.text = page.pages[idx];
    }
    function reportMetrics() {
        backEnd.setViewportMetrics(
            Math.max(0, Math.round(container.width - 2 * page.pad)),
            Math.max(0, Math.round(container.height)),
            settings.fontSize);
    }
    function toggleFullScreen() {
        const w = Window.window;
        if (w)
            w.visibility === Window.FullScreen ? w.showNormal() : w.showFullScreen();
    }
    // Debounced re-pagination when the window is resized/rotated or the
    // font size changes; the C++ side re-slices the current chapter and
    // onPagesReady() restores the position by fraction.
    Timer {
        id: metricsTimer
        interval: 250
        onTriggered: page.reportMetrics()
    }

    Connections {
        target: settings
        function onFontSizeChanged() { metricsTimer.restart(); }
    }

    onCurrentPageChanged: page.updatePageText()

    // On Android, StandardPaths.DownloadLocation is the app-private
    // external-files directory (empty and useless as a starting point),
    // and the system picker ignores an initial folder it cannot map.
    // Leave currentFolder empty there and let the picker start at Recents.
    readonly property bool mobileOs: Qt.platform.os === "android" || Qt.platform.os === "ios"
    readonly property url defaultFolder: page.mobileOs ? "" : StandardPaths.writableLocation(StandardPaths.DownloadLocation)

    FileDialog {
        id: fileDialog
        title: "打开 EPUB"
        fileMode: FileDialog.OpenFile
        nameFilters: ["EPUB (*.epub)"]
        currentFolder: settings.lastFolder ? settings.lastFolder : page.defaultFolder
        onAccepted: {
            libDrawer.close();
            page.openBook(selectedFile);
        }
    }

    FolderDialog {
        id: folderDialog
        title: "选择书库文件夹"
        currentFolder: settings.lastFolder ? settings.lastFolder : page.defaultFolder
        onAccepted: {
            // selectedFolder is the user's choice; currentFolder stays at
            // the initial directory (on Android the platform helper returns
            // the picked tree in selectedFiles, not in directory()).
            const picked = selectedFolder.toString() ? selectedFolder : currentFolder;
            settings.lastFolder = picked;
            backEnd.loadFolder(picked);
        }
    }

    Rectangle {
        id: container
        anchors.fill: parent
        color: page.bgColor
        border.width: dropArea.containsDrag ? 3 : 0
        border.color: "#c0392b"
        clip: true
        onWidthChanged: metricsTimer.restart()
        onHeightChanged: metricsTimer.restart()

        // Only the current screen-height page is rendered: its texture is
        // always one screen tall, however long the chapter is.
        Text {
            id: bookText
            objectName: "bookText"
            x: page.pad
            width: parent.width - 2 * page.pad
            height: container.height
            clip: true
            color: page.fgColor
            font.pixelSize: settings.fontSize
            textFormat: Text.RichText
            wrapMode: Text.WordWrap

            onLinkActivated: (link) => {
                const hashPos = link.indexOf('#');
                const filePart = hashPos >= 0 ? link.slice(0, hashPos) : link;
                page.pendingAnchor = hashPos >= 0 ? page.decodeFrag(link.slice(hashPos + 1)) : "";
                if (link.startsWith("http://") || link.startsWith("https://")
                    || link.startsWith("mailto:") || link.startsWith("tel:"))
                    Qt.openUrlExternally(link);
                else if (page.pendingAnchor && filePart === ""
                         && page.anchorMap[page.pendingAnchor] !== undefined) {
                    // Same-chapter anchor ("#id"): jump in place by flip,
                    // without reloading/re-slicing the chapter.
                    const dest = page.anchorMap[page.pendingAnchor] + 1;
                    page.pendingAnchor = "";
                    if (page.flipping)
                        page.finishFlip();
                    if (dest !== page.currentPage)
                        page.startFlip(dest, dest > page.currentPage ? 1 : -1);
                } else {
                    backEnd.loadPageByLink(link);
                }
            }

            onLinkHovered: (link) => {
                if (!link || page.compact)
                    return;
                toolTip.x = Math.min(container.width - 220, hoverHandler.point.position.x + 10);
                toolTip.y = hoverHandler.point.position.y + 10;
                toolTip.text = link;
                toolTip.show(link);
            }

            HoverHandler {
                id: hoverHandler
                enabled: !page.compact && parent.hoveredLink.length > 0
                cursorShape: Qt.PointingHandCursor
                onHoveredChanged: { if (!hovered) toolTip.hide(); }
            }

            TapHandler {
                onTapped: (eventPoint) => {
                    page.forceActiveFocus();
                    if (hoverHandler.hovered)
                        return;
                    const fx = eventPoint.position.x / Math.max(1, bookText.width);
                    const vy = eventPoint.position.y / Math.max(1, container.height);
                    if (fx < 0.28 && vy > 0.08 && vy < 0.92)
                        page.previousPage();
                    else if (fx > 0.72 && vy > 0.08 && vy < 0.92)
                        page.nextPage();
                    else if (page.compact && vy > 0.3 && vy < 0.7)
                        page.chromeVisible = !page.chromeVisible;
                }
            }

            // Horizontal swipe to turn the page (touch and mouse drag).
            // Takes over from the TapHandler past the threshold so a swipe
            // never also registers as a tap (zone flip / chrome toggle /
            // link activation); a plain tap is unaffected. Direction
            // decides, regardless of where the swipe started.
            DragHandler {
                id: swipeHandler
                target: null
                grabPermissions: PointerHandler.CanTakeOverFromAnything
                property real dragDx: 0
                property real dragDy: 0
                onTranslationChanged: (delta) => {
                    dragDx += delta.x;
                    dragDy += delta.y;
                }
                onActiveChanged: {
                    if (active)
                        return;
                    const dx = dragDx;
                    const dy = dragDy;
                    dragDx = 0;
                    dragDy = 0;
                    const minSwipe = Math.max(48, container.width * 0.12);
                    if (Math.abs(dx) >= minSwipe && Math.abs(dx) > Math.abs(dy) * 1.5) {
                        if (dx < 0)
                            page.nextPage();
                        else
                            page.previousPage();
                    }
                }
            }

            WheelHandler {
                property real lastFlipAt: 0
                onWheel: (event) => {
                    const now = Date.now();
                    if (now - lastFlipAt < 180)
                        return;
                    lastFlipAt = now;
                    if (event.angleDelta.y > 0)
                        page.previousPage();
                    else if (event.angleDelta.y < 0)
                        page.nextPage();
                }
            }

            ToolTip {
                id: toolTip
                timeout: 3000
            }
        }

        // Outgoing page during a flip: rotates around the hinge edge in 3D.
        Item {
            id: flipLayer
            anchors.fill: parent
            visible: page.flipping
            property real flipAngle: 0

            transform: Rotation {
                axis: Qt.vector3d(0, 1, 0)
                angle: flipLayer.flipAngle
                origin.x: page.flipDir > 0 ? container.width - page.pad : page.pad
                origin.y: container.height / 2
            }

            Text {
                id: frontText
                x: page.pad
                width: container.width - 2 * page.pad
                height: container.height
                clip: true
                color: page.fgColor
                font.pixelSize: settings.fontSize
                textFormat: Text.RichText
                wrapMode: Text.WordWrap
            }

            Rectangle {
                x: frontText.x
                y: frontText.y
                width: frontText.width
                height: frontText.height
                color: "black"
                opacity: 0.28 * Math.abs(Math.sin(flipLayer.flipAngle * Math.PI / 180))
            }

            NumberAnimation {
                id: flipAnim
                target: flipLayer
                property: "flipAngle"
                duration: 500
                easing.type: Easing.InOutQuad
                onStopped: page.finishFlip()
            }
        }
    }

    DropArea {
        id: dropArea
        anchors.fill: parent
        onEntered: (drag) => {
            drag.accepted = drag.hasUrls
                && String(drag.urls[0]).toLowerCase().endsWith(".epub");
        }
        onDropped: (drop) => {
            if (drop.urls.length > 0)
                page.openBook(String(drop.urls[0]));
        }
    }

    Drawer {
        id: tocDrawer
        width: page.compact ? Math.min(page.width * 0.85, 420) : page.width * 0.38
        height: parent.height
        modal: true
        background: Rectangle { color: page.bgColor }

        ColumnLayout {
            anchors.fill: parent
            anchors.margins: 8
            spacing: 6

            RowLayout {
                Layout.fillWidth: true
                Label {
                    text: "目录"
                    font.pixelSize: settings.fontSize
                    color: page.fgColor
                    Layout.fillWidth: true
                }
                Button {
                    text: "✕"
                    onClicked: tocDrawer.close()
                }
            }

            ETreeView {
                id: tocTree
                Layout.fillWidth: true
                Layout.fillHeight: true
                model: backEnd.tocModel
                fontPixelSize: Math.max(14, settings.fontSize - 2)
                rowMinHeight: page.compact ? 44 : 36
                foreground: page.fgColor
                onItemSelected: (name, path) => {
                    tocDrawer.close();
                    const hashPos = String(path).indexOf('#');
                    page.pendingAnchor = hashPos >= 0 ? page.decodeFrag(String(path).slice(hashPos + 1)) : "";
                    backEnd.loadPageByToc(path);
                }
                onVisibleChanged: { if (visible) expandRecursively(0, 2); }
            }
        }
    }

    Drawer {
        id: libDrawer
        edge: Qt.RightEdge
        width: tocDrawer.width
        height: parent.height
        modal: true
        background: Rectangle { color: page.bgColor }

        ColumnLayout {
            anchors.fill: parent
            anchors.margins: 8
            spacing: 6

            RowLayout {
                Layout.fillWidth: true
                Label {
                    text: "书库"
                    font.pixelSize: settings.fontSize
                    color: page.fgColor
                    Layout.fillWidth: true
                }
                Button {
                    text: "✕"
                    onClicked: libDrawer.close()
                }
            }

            Label {
                visible: backEnd.libraryCount === 0
                Layout.fillWidth: true
                wrapMode: Text.WordWrap
                text: page.mobileOs
                      ? "书库为空：用下方「选择文件夹…」选择含 EPUB 的文件夹（如 Download），或用「打开文件…」选择单个文件。"
                      : "书库为空：用下方按钮选择文件夹或单个 EPUB 文件。"
                color: page.fgColor
                font.pixelSize: Math.max(14, settings.fontSize - 2)
            }

            ETreeView {
                id: libTree
                Layout.fillWidth: true
                Layout.fillHeight: true
                model: backEnd.epubModel
                fontPixelSize: Math.max(14, settings.fontSize - 2)
                rowMinHeight: page.compact ? 44 : 36
                foreground: page.fgColor
                onItemSelected: (name, path) => {
                    libDrawer.close();
                    page.openBook(path);
                }
            }

            RowLayout {
                Layout.fillWidth: true
                Button {
                    text: "打开文件…"
                    Layout.fillWidth: true
                    implicitHeight: page.compact ? 44 : implicitHeight
                    onClicked: fileDialog.open()
                }
                Button {
                    text: "选择文件夹…"
                    Layout.fillWidth: true
                    implicitHeight: page.compact ? 44 : implicitHeight
                    onClicked: folderDialog.open()
                }
            }
        }
    }

    // Non-interactive while parsing/unzipping in the background thread.
    Item {
        anchors.fill: parent
        visible: backEnd.busy
        enabled: visible
        z: 10

        Rectangle {
            anchors.fill: parent
            color: "#66000000"
        }
        Column {
            anchors.centerIn: parent
            spacing: 8
            BusyIndicator {
                anchors.horizontalCenter: parent.horizontalCenter
                // Explicit size: the Material style otherwise reports a
                // collapsed implicit height and the spinner is clipped
                // behind the label below it.
                width: 44
                height: 44
                running: parent.parent.visible
            }
            Label {
                anchors.horizontalCenter: parent.horizontalCenter
                text: "正在打开…"
                color: "white"
            }
        }
        MouseArea { anchors.fill: parent }
    }

    Dialog {
        id: errorDialog
        modal: true
        anchors.centerIn: parent
        width: Math.min(parent.width * 0.9, 440)
        title: "打开失败"
        standardButtons: Dialog.Ok
        Label {
            id: errorText
            width: parent.width
            wrapMode: Text.WordWrap
        }
    }

    Dialog {
        id: aboutDialog
        modal: true
        anchors.centerIn: parent
        // Responsive in both orientations: sized against the WINDOW (not
        // the Page, whose height excludes header/footer): on a landscape
        // phone the page is only ~200dp tall, and a dialog sized from it
        // left zero height for the content once the Material Dialog
        // subtracted its title/footer/padding.
        width: Math.min(page.winW * (page.compact ? 0.94 : 0.9), page.compact ? 560 : 640)
        height: Math.min(page.winH * (page.winH < 420 ? 0.94 : (page.compact ? 0.92 : 0.85)), 620)
        title: "关于"

        // Flickable + Text sized to the viewport width. The previous
        // ScrollView+TextEdit bound the editor width to the scroll area's
        // content item (as wide as the longest unwrapped line), so text
        // was clipped at both edges instead of wrapping; on Android
        // Material the anchored ScrollView also collapsed to zero height
        // in landscape. Reset the scroll offset on open so the dialog
        // always starts at the top of the changelog.
        Flickable {
            id: aboutFlick
            anchors.fill: parent
            clip: true
            contentWidth: width
            contentHeight: aboutBody.implicitHeight
            boundsBehavior: Flickable.StopAtBounds
            flickableDirection: Flickable.VerticalFlick

            Text {
                id: aboutBody
                // Reserve a gutter so the overlay scrollbar never covers
                // the last character of a line.
                width: Math.max(0, aboutFlick.width - 12)
                textFormat: Text.MarkdownText
                wrapMode: Text.WrapAtWordBoundaryOrAnywhere
                text: "**NestRead** " + Application.version + "\n\n"
                      + "轻量 EPUB 阅读器（桌面 / Android / WebAssembly）\n\n---\n\n"
                      + page.aboutText
                // Body color follows the dialog palette (adapts to dark
                // system themes); links get an explicit readable blue
                // (the Material default was near-white on white).
                linkColor: "#1976d2"
                font.pixelSize: 15
                lineHeight: 1.35
                lineHeightMode: Text.ProportionalHeight
                onLinkActivated: (link) => Qt.openUrlExternally(link)
            }
            ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded }
        }

        onOpened: {
            aboutFlick.contentY = 0;
            aboutFlick.contentX = 0;
        }

        footer: Item {
            implicitHeight: aboutCloseButton.implicitHeight + 8
            Button {
                id: aboutCloseButton
                anchors.right: parent.right
                anchors.rightMargin: 4
                anchors.verticalCenter: parent.verticalCenter
                text: "确定"
                flat: Qt.platform.os === "android"
                implicitHeight: page.compact ? 44 : implicitHeight
                onClicked: aboutDialog.close()
            }
        }
    }

    Dialog {
        id: renditionDialog
        objectName: "renditionDialog"
        modal: true
        anchors.centerIn: parent
        width: Math.min(parent.width * 0.9, 420)
        title: "选择版本"
        standardButtons: Dialog.Cancel

        ColumnLayout {
            anchors.fill: parent
            spacing: 6

            Repeater {
                model: backEnd.renditionTitles
                delegate: Button {
                    Layout.fillWidth: true
                    text: (index === backEnd.currentRendition ? "✓ " : "") + modelData
                    onClicked: {
                        page.suppressRenditionPicker = true;
                        page.renditionAutoPath = backEnd.bookPath;
                        page.rememberRenditionChoice(index);
                        renditionDialog.close();
                        backEnd.openRendition(index);
                    }
                }
            }
            Label {
                Layout.fillWidth: true
                wrapMode: Text.WordWrap
                color: page.fgColor
                text: "不同版本可能有不同的排版、目录与内容。"
            }
        }
    }

    header: ToolBar {
        visible: page.chromeVisible || !page.compact
        // Clear of the status bar / display cutout on edge-to-edge displays.
        topPadding: SafeArea.margins.top
        // Slimmer than the Material default (56dp) on mobile.
        height: page.mobileOs ? 46 + topPadding : implicitHeight

        RowLayout {
            anchors.fill: parent
            Label {
                text: backEnd.bookTitle || "EPUB 阅读器"
                // Material ToolBar on Android is filled blue; the dark
                // reading foreground is near-unreadable on it.
                color: Qt.platform.os === "android" ? "white" : page.fgColor
                elide: Text.ElideRight
                Layout.fillWidth: true
                Layout.leftMargin: 10
            }
            Button {
                // Text labels, not ☀/☾ glyphs: Android's default font has
                // no glyph for them and they rendered as tofu boxes.
                text: settings.dark ? "日间" : "夜间"
                flat: true
                ToolTip.text: settings.dark ? "浅色" : "深色"
                ToolTip.visible: hovered
                onClicked: settings.dark = !settings.dark
            }
            Button {
                // Fullscreen toggling makes no sense on mobile (the window
                // already fills the screen; showing "normal" would shrink
                // it back to a floating window).
                visible: !page.compact && !page.mobileOs
                text: "全屏"
                flat: true
                ToolTip.text: "全屏 (F)"
                ToolTip.visible: hovered
                onClicked: page.toggleFullScreen()
            }
            Button {
                visible: backEnd.renditionTitles.length > 1
                text: "版本"
                flat: true
                ToolTip.text: "选择 rendition 版本"
                ToolTip.visible: hovered
                onClicked: renditionDialog.open()
            }
            Button {
                text: "关于"
                flat: true
                onClicked: aboutDialog.open()
            }
        }
    }

    footer: ToolBar {
        visible: page.chromeVisible || !page.compact
        // Clear of the gesture bar on edge-to-edge mobile displays.
        bottomPadding: SafeArea.margins.bottom
        // Slimmer than Material default + 48dp buttons on mobile.
        height: page.mobileOs ? 44 + bottomPadding : implicitHeight

        RowLayout {
            anchors.fill: parent
            spacing: page.compact ? 2 : 4

            // Compact (phone) layout: flat buttons with capped widths and
            // a smaller font. The previous implicit widths (Material style
            // minimums) summed past a phone's ~350dp width, pushing ‹ ›
            // partly off-screen and A+/A- (the only way to shrink the text)
            // completely out of reach. flat also fixes contrast: non-flat
            // Material buttons inside a ToolBar drew a light pill with the
            // toolbar's white foreground text on it.
            Button {
                text: "目录"
                flat: true
                implicitHeight: page.compact ? 44 : implicitHeight
                Layout.preferredWidth: page.compact ? 52 : implicitWidth
                onClicked: tocDrawer.open()
            }
            Button {
                text: "书库"
                flat: true
                implicitHeight: page.compact ? 44 : implicitHeight
                Layout.preferredWidth: page.compact ? 52 : implicitWidth
                onClicked: libDrawer.open()
            }
            Button {
                visible: backEnd.renditionTitles.length > 1
                text: "版本"
                flat: true
                implicitHeight: page.compact ? 44 : implicitHeight
                Layout.preferredWidth: page.compact ? 52 : implicitWidth
                onClicked: renditionDialog.open()
            }
            Button {
                text: "‹"
                flat: true
                implicitHeight: page.compact ? 44 : implicitHeight
                Layout.preferredWidth: page.compact ? 44 : implicitWidth
                onClicked: page.previousPage()
            }
            Label {
                readonly property bool hasBook: backEnd.chapterCount > 0
                text: hasBook
                      ? (backEnd.currentChapter + 1) + "/" + backEnd.chapterCount
                        + " · " + page.currentPage + "/" + page.pageCount
                      : (page.compact ? "未打开" : "尚未打开书籍（可拖放 .epub 文件到此处）")
                color: Qt.platform.os === "android" ? "white" : page.fgColor
                elide: Text.ElideMiddle
                Layout.fillWidth: true
                Layout.minimumWidth: 0
                horizontalAlignment: Text.AlignHCenter
            }
            Button {
                text: "›"
                flat: true
                implicitHeight: page.compact ? 44 : implicitHeight
                Layout.preferredWidth: page.compact ? 44 : implicitWidth
                onClicked: page.nextPage()
            }
            Button {
                text: "A-"
                flat: true
                implicitHeight: page.compact ? 44 : implicitHeight
                Layout.preferredWidth: page.compact ? 42 : implicitWidth
                onClicked: settings.fontSize = Math.max(14, settings.fontSize - 2)
            }
            Button {
                text: "A+"
                flat: true
                implicitHeight: page.compact ? 44 : implicitHeight
                Layout.preferredWidth: page.compact ? 42 : implicitWidth
                onClicked: settings.fontSize = Math.min(32, settings.fontSize + 2)
            }
        }
    }

    focus: true
    Keys.onPressed: (event) => {
        switch (event.key) {
        case Qt.Key_Left: case Qt.Key_Up: case Qt.Key_PageUp:
            page.previousPage(); break;
        case Qt.Key_Right: case Qt.Key_Down: case Qt.Key_PageDown: case Qt.Key_Space:
            page.nextPage(); break;
        case Qt.Key_Home:
            backEnd.loadPageByIndex(0); break;
        case Qt.Key_End:
            backEnd.loadPageByIndex(backEnd.chapterCount - 1); break;
        case Qt.Key_F:
            page.toggleFullScreen(); break;
        case Qt.Key_C:
            tocDrawer.visible ? tocDrawer.close() : tocDrawer.open(); break;
        case Qt.Key_B:
            libDrawer.visible ? libDrawer.close() : libDrawer.open(); break;
        case Qt.Key_O:
            fileDialog.open(); break;
        case Qt.Key_Plus: case Qt.Key_Equal:
            settings.fontSize = Math.min(32, settings.fontSize + 2); break;
        case Qt.Key_Minus:
            settings.fontSize = Math.max(14, settings.fontSize - 2); break;
        case Qt.Key_Q:
            Qt.quit(); break;
        case Qt.Key_Escape: case Qt.Key_Backspace:
            // Android's Back button arrives as Escape/Backspace. Without
            // this it falls through to the window and exits the app even
            // with a drawer or dialog open. Close the topmost layer first;
            // at the top level leave it unhandled so Back exits normally.
            if (errorDialog.visible) {
                errorDialog.close();
            } else if (aboutDialog.visible) {
                aboutDialog.close();
            } else if (renditionDialog.visible) {
                renditionDialog.close();
            } else if (tocDrawer.visible) {
                tocDrawer.close();
            } else if (libDrawer.visible) {
                libDrawer.close();
            } else if (page.flipping) {
                page.finishFlip();
            } else if (page.compact && !page.chromeVisible) {
                page.chromeVisible = true;
            } else {
                return; // leave the key unhandled
            }
            break;
        default:
            return; // leave the key unhandled
        }
        event.accepted = true;
    }

    Connections {
        target: backEnd

        function onPageLoaded(data, bUrl, name) {
            // Text content arrives paginated via onPagesReady(); only the
            // base URL (for relative images/links) is needed here.
            bookText.baseUrl = bUrl;
        }
        function onPagesReady(pagesList, anchors, name) {
            page.finishFlip();
            const oldCount = page.pageCount;
            const frac = oldCount > 1 ? (page.currentPage - 1) / (oldCount - 1) : 0;
            const sameChapter = name === page.chapterName;
            page.chapterName = name;
            page.pages = pagesList;
            page.anchorMap = anchors || {};
            page.pageCount = Math.max(1, pagesList.length);

            if (page.pendingAnchor) {
                const idx = page.anchorMap[page.pendingAnchor];
                page.currentPage = idx !== undefined ? idx + 1 : 1;
                page.pendingAnchor = "";
            } else if (page.jumpToLast) {
                page.jumpToLast = false;
                page.currentPage = page.pageCount;
            } else if (sameChapter) {
                // Re-pagination after resize/font change: keep the position.
                page.currentPage = 1 + Math.round(frac * (page.pageCount - 1));
            } else {
                page.currentPage = 1;
            }
            page.currentPage = Math.max(1, Math.min(page.currentPage, page.pageCount));
            page.updatePageText();
        }
        function onFileLoaded(title) {
            page.suppressRenditionPicker = false;
            page.forceActiveFocus();
        }
        function onRenditionsChanged() {
            if (page.suppressRenditionPicker || backEnd.renditionTitles.length < 2)
                return;
            // Auto-apply a remembered choice only once per book opening;
            // later switches (e.g. from the browser) must not be overridden.
            if (page.renditionAutoPath === backEnd.bookPath)
                return;
            const saved = page.savedRendition(backEnd.bookPath);
            if (saved > 0 && saved !== backEnd.currentRendition
                && saved < backEnd.renditionTitles.length) {
                page.renditionAutoPath = backEnd.bookPath;
                page.suppressRenditionPicker = true;
                backEnd.openRendition(saved);
            } else if (saved < 0) {
                page.renditionAutoPath = backEnd.bookPath;
                renditionDialog.open();
            } else {
                page.renditionAutoPath = backEnd.bookPath;
            }
        }
        function onCurrentChapterChanged() {
            page.rememberChapter();
        }
        function onAbout(info) {
            page.aboutText = info;
        }
        function onErrorOccurred(message) {
            errorText.text = message;
            errorDialog.open();
        }
    }

    Component.onCompleted: {
        forceActiveFocus();
        backEnd.aboutInfo();
        metricsTimer.start();

        const initial = (typeof initialBookPath !== "undefined") ? initialBookPath : "";
        if (initial) {
            page.openBook(initial);
        } else if (settings.lastBook && backEnd.fileExists(settings.lastBook)) {
            page.openBook(settings.lastBook);
        }

        if (settings.lastFolder) {
            backEnd.loadFolder(settings.lastFolder);
        } else if (!page.mobileOs) {
            const downloads = StandardPaths.writableLocation(StandardPaths.DownloadLocation);
            if (downloads) {
                folderDialog.currentFolder = downloads;
                backEnd.loadFolder(downloads);
            }
        }
        // On mobile there is no default folder to scan (scoped storage):
        // the library starts empty with a hint, and "选择文件夹…" grants
        // access to the folder the user picks.
    }
}
