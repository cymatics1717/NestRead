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
    readonly property int pad: compact ? 14 : 40
    // Long lines are hard to read: cap the text measure and centre it,
    // like Foliate's max-width setting.
    readonly property int maxTextWidth: 920
    readonly property real textWidth: Math.min(container.width - 2 * pad, maxTextWidth)
    readonly property real textX: pad + Math.max(0, (container.width - 2 * pad - textWidth) / 2)
    readonly property color bgColor: settings.dark ? "#16181b" : "#f7f3ec"
    readonly property color fgColor: settings.dark ? "#e6e2da" : "#2a2622"
    readonly property color barColor: settings.dark ? "#1e2126" : "#efe9df"
    readonly property color surfaceColor: settings.dark ? "#24262b" : "#fbf8f3"
    readonly property color accentColor: settings.dark ? "#8ab4f8" : "#2f6b9a"
    readonly property color dividerColor: settings.dark ? "#34373d" : "#ddd4c6"
    readonly property int headerH: page.mobileOs ? 46 + SafeArea.margins.top : 46
    readonly property int footerH: page.mobileOs ? 48 + SafeArea.margins.bottom : 44
    // Overall position in the book, drawn as a hairline in the footer.
    readonly property real readingProgress: backEnd.chapterCount > 0
        ? Math.min(1, Math.max(0, ((backEnd.currentChapter + (page.currentPage - 1) / Math.max(1, page.pageCount))
                                  / backEnd.chapterCount)))
        : 0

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
    property bool chromeVisible: true // hideable bars (centre tap / idle on desktop)
    property double lastChromeActivity: Date.now()
    // Fast page-turn feedback while scrubbing the footer progress slider.
    property bool scrubbing: false
    property real scrubTarget: 0
    property real pageShift: 0
    property real pageOpacity: 1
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
        // Interruptible flip: finish the running animation and start the
        // next turn immediately so fast repeated taps keep advancing.
        if (page.flipping)
            page.finishFlip();
        if (page.currentPage < page.pageCount) {
            page.startFlip(page.currentPage + 1, 1);
        } else if (backEnd.currentChapter + 1 < backEnd.chapterCount) {
            backEnd.forward();
        }
    }
    function previousPage() {
        if (page.flipping)
            page.finishFlip();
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
            Math.max(0, Math.round(page.textWidth)),
            Math.max(0, Math.round(container.height)),
            settings.fontSize);
    }

    // Foliate-style chrome: header/footer can be hidden while reading and
    // come back on any pointer activity. Their layout space is kept (the
    // Page header/footer Items have a fixed height), so this never triggers
    // re-pagination.
    function chromeActivity() {
        page.chromeVisible = true;
        page.lastChromeActivity = Date.now();
    }

    function seekTo(v) {
        page.scrubbing = false;
        scrubTimer.stop();
        page.pageShift = 0;
        page.pageOpacity = 1;
        if (backEnd.chapterCount <= 0)
            return;
        const chapter = Math.min(backEnd.chapterCount - 1, Math.floor(v * backEnd.chapterCount));
        if (chapter === backEnd.currentChapter) {
            const pages = Math.max(1, page.pageCount);
            const frac = v * backEnd.chapterCount - chapter;
            const dest = Math.min(pages, 1 + Math.floor(Math.max(0, frac) * pages));
            if (dest !== page.currentPage) {
                if (page.flipping)
                    page.finishFlip();
                page.startFlip(dest, dest > page.currentPage ? 1 : -1);
            }
            return;
        }
        backEnd.loadPageByIndex(chapter);
    }

    // While dragging, chase the finger: real flips inside the current
    // chapter, chapter loads across chapters, at most every 150 ms and only
    // when the backend is not already slicing.
    function scrubStep() {
        if (!page.scrubbing || backEnd.chapterCount <= 0) {
            scrubTimer.stop();
            return;
        }
        if (backEnd.busy) {
            scrubTimer.start();
            return;
        }
        const chapter = Math.min(backEnd.chapterCount - 1, Math.floor(page.scrubTarget * backEnd.chapterCount));
        if (chapter === backEnd.currentChapter) {
            const pages = Math.max(1, page.pageCount);
            const frac = page.scrubTarget * backEnd.chapterCount - chapter;
            const dest = Math.min(pages, 1 + Math.floor(Math.max(0, frac) * pages));
            if (dest !== page.currentPage) {
                if (page.flipping)
                    page.finishFlip();
                page.startFlip(dest, dest > page.currentPage ? 1 : -1);
            }
            scrubTimer.start();
            return;
        }
        page.pageShift = chapter > backEnd.currentChapter ? 40 : -40;
        page.pageOpacity = 0.35;
        backEnd.loadPageByIndex(chapter);
        scrubTimer.start();
    }

    Timer {
        id: scrubTimer
        interval: 150
        repeat: false
        onTriggered: page.scrubStep()
    }

    // Hold-to-repeat on the footer turn buttons: one page every 50 ms.
    Timer {
        id: pageRepeatTimer
        interval: 50
        repeat: true
        property int dir: 0
        onTriggered: {
            if (backEnd.busy)
                return; // pause while a chapter is being parsed/sliced
            if (dir > 0)
                page.nextPage();
            else if (dir < 0)
                page.previousPage();
        }
    }

    // Poll-based idle check (mirrors the Rust implementation): hiding never
    // changes the layout height because the header/footer Items keep theirs.
    Timer {
        interval: 1000
        running: true
        repeat: true
        onTriggered: {
            if (!page.mobileOs && backEnd.chapterCount > 0 && page.chromeVisible
                    && !tocDrawer.visible && !libDrawer.visible
                    && !pageRepeatTimer.running
                    && !errorDialog.visible && !aboutDialog.visible && !renditionDialog.visible
                    && !backEnd.busy
                    && Date.now() - page.lastChromeActivity > 5000)
                page.chromeVisible = false;
        }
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
        border.color: page.accentColor
        clip: true
        onWidthChanged: metricsTimer.restart()
        onHeightChanged: metricsTimer.restart()

        // Only the current screen-height page is rendered: its texture is
        // always one screen tall, however long the chapter is.
        // Reveals the chrome on pointer movement (hover only, no clicks).
        MouseArea {
            anchors.fill: parent
            hoverEnabled: true
            acceptedButtons: Qt.NoButton
            onPositionChanged: page.chromeActivity()
        }

        Text {
            id: bookText
            objectName: "bookText"
            x: page.textX + page.pageShift
            width: page.textWidth
            opacity: page.pageOpacity
            Behavior on x { NumberAnimation { duration: 130; easing.type: Easing.OutCubic } }
            Behavior on opacity { NumberAnimation { duration: 130 } }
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
                    if (fx < 0.28 && vy > 0.08 && vy < 0.92) {
                        page.chromeActivity();
                        page.previousPage();
                    } else if (fx > 0.72 && vy > 0.08 && vy < 0.92) {
                        page.chromeActivity();
                        page.nextPage();
                    } else if (vy > 0.3 && vy < 0.7) {
                        page.chromeVisible = !page.chromeVisible;
                        if (page.chromeVisible)
                            page.chromeActivity();
                    }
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
                        page.chromeActivity();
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
                    page.chromeActivity();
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
                x: page.textX
                width: page.textWidth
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
                duration: 300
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
        width: page.compact ? Math.min(page.width * 0.85, 420) : Math.min(page.width * 0.38, 520)
        height: parent.height
        modal: true
        background: Rectangle { color: page.bgColor }
        onOpened: page.chromeVisible = true
        onClosed: page.chromeActivity()

        ColumnLayout {
            anchors.fill: parent
            anchors.margins: 12
            spacing: 6

            RowLayout {
                Layout.fillWidth: true
                Label {
                    text: "目录"
                    font.pixelSize: 18
                    font.bold: true
                    color: page.fgColor
                    Layout.fillWidth: true
                }
                ChromeButton {
                    text: "✕"
                    fgColor: page.fgColor
                    accentColor: page.accentColor
                    dense: page.compact
                    onClicked: tocDrawer.close()
                }
            }
            Rectangle {
                Layout.fillWidth: true
                Layout.preferredHeight: 1
                color: page.dividerColor
            }

            ETreeView {
                id: tocTree
                Layout.fillWidth: true
                Layout.fillHeight: true
                model: backEnd.tocModel
                fontPixelSize: Math.max(14, settings.fontSize - 2)
                rowMinHeight: page.compact ? 44 : 38
                foreground: page.fgColor
                highlightColor: page.accentColor
                dark: settings.dark
                wrapRows: true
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
        onOpened: page.chromeVisible = true
        onClosed: page.chromeActivity()

        ColumnLayout {
            anchors.fill: parent
            anchors.margins: 12
            spacing: 6

            RowLayout {
                Layout.fillWidth: true
                Label {
                    text: "书库"
                    font.pixelSize: 18
                    font.bold: true
                    color: page.fgColor
                    Layout.fillWidth: true
                }
                ChromeButton {
                    text: "✕"
                    fgColor: page.fgColor
                    accentColor: page.accentColor
                    dense: page.compact
                    onClicked: libDrawer.close()
                }
            }
            Rectangle {
                Layout.fillWidth: true
                Layout.preferredHeight: 1
                color: page.dividerColor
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
                rowMinHeight: page.compact ? 44 : 38
                foreground: page.fgColor
                highlightColor: page.accentColor
                dark: settings.dark
                onItemSelected: (name, path) => {
                    libDrawer.close();
                    page.openBook(path);
                }
            }

            RowLayout {
                Layout.fillWidth: true
                spacing: 8
                ChromeButton {
                    text: "打开文件…"
                    fgColor: page.fgColor
                    accentColor: page.accentColor
                    dense: page.compact
                    Layout.fillWidth: true
                    onClicked: fileDialog.open()
                }
                ChromeButton {
                    text: "选择文件夹…"
                    fgColor: page.fgColor
                    accentColor: page.accentColor
                    dense: page.compact
                    Layout.fillWidth: true
                    onClicked: folderDialog.open()
                }
            }
        }
    }

    // Non-interactive while parsing/unzipping in the background thread.
    Item {
        anchors.fill: parent
        visible: backEnd.busy && !page.scrubbing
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
        onOpened: page.chromeVisible = true
        onClosed: page.chromeActivity()
        background: Rectangle {
            color: page.surfaceColor
            radius: 10
            border.width: 1
            border.color: page.dividerColor
        }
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
        onClosed: page.chromeActivity()
        background: Rectangle {
            color: page.surfaceColor
            radius: 10
            border.width: 1
            border.color: page.dividerColor
        }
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
            page.chromeVisible = true;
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
        onOpened: page.chromeVisible = true
        onClosed: page.chromeActivity()
        background: Rectangle {
            color: page.surfaceColor
            radius: 10
            border.width: 1
            border.color: page.dividerColor
        }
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

    Menu {
        id: chromeMenu
        MenuItem {
            text: "书库"
            onTriggered: libDrawer.open()
        }
        MenuItem {
            text: "浏览器预览"
            onTriggered: {
                if (backEnd.serverUrl)
                    Qt.openUrlExternally(backEnd.serverUrl);
            }
        }
        MenuItem {
            text: "全屏"
            visible: !page.compact && !page.mobileOs
            onTriggered: page.toggleFullScreen()
        }
        MenuItem {
            text: "选择版本…"
            visible: backEnd.renditionTitles.length > 1
            onTriggered: renditionDialog.open()
        }
        MenuSeparator {}
        MenuItem {
            text: "A− 缩小字号"
            onTriggered: settings.fontSize = Math.max(14, settings.fontSize - 2)
        }
        MenuItem {
            text: "A+ 放大字号"
            onTriggered: settings.fontSize = Math.min(32, settings.fontSize + 2)
        }
        MenuItem {
            text: "关于"
            onTriggered: aboutDialog.open()
        }
    }

    header: Item {
        implicitHeight: page.headerH

        ToolBar {
            anchors.fill: parent
            visible: page.chromeVisible
            background: Rectangle { color: page.barColor }
            topPadding: SafeArea.margins.top

            RowLayout {
                anchors.fill: parent
                spacing: 2
                Item {
                    Layout.fillWidth: true
                    Layout.minimumWidth: 0
                    implicitHeight: page.headerH

                    Column {
                        anchors.centerIn: parent
                        width: parent.width
                        spacing: 0
                        Label {
                            width: parent.width
                            text: "目录"
                            color: page.fgColor
                            font.pixelSize: 15
                            font.bold: true
                            horizontalAlignment: Text.AlignHCenter
                            elide: Text.ElideRight
                        }
                        Label {
                            width: parent.width
                            text: backEnd.bookTitle || "NestRead"
                            color: page.fgColor
                            opacity: 0.6
                            font.pixelSize: 12
                            horizontalAlignment: Text.AlignHCenter
                            elide: Text.ElideRight
                        }
                    }
                    MouseArea {
                        anchors.fill: parent
                        onClicked: tocDrawer.open()
                    }
                }
                Item {
                    Layout.preferredWidth: 20
                    Layout.preferredHeight: 20
                    BusyIndicator {
                        anchors.centerIn: parent
                        visible: backEnd.busy
                        running: visible
                        width: 16
                        height: 16
                    }
                }
                ChromeButton {
                    // Text labels, not ☀/☾ glyphs: Android's default font has
                    // no glyph for them and they rendered as tofu boxes.
                    text: settings.dark ? "日间" : "夜间"
                    fgColor: page.fgColor
                    accentColor: page.accentColor
                    dense: page.compact
                    onClicked: settings.dark = !settings.dark
                }
                ChromeButton {
                    text: "菜单"
                    fgColor: page.fgColor
                    accentColor: page.accentColor
                    dense: page.compact
                    onClicked: chromeMenu.popup()
                }
            }
        }

        // Reveal the chrome again from the reserved band when it is hidden.
        MouseArea {
            anchors.fill: parent
            hoverEnabled: true
            acceptedButtons: Qt.NoButton
            visible: !page.chromeVisible
            onPositionChanged: page.chromeActivity()
        }
    }

    footer: Item {
        implicitHeight: page.footerH

        ToolBar {
            anchors.fill: parent
            visible: page.chromeVisible
            topPadding: 2
            bottomPadding: SafeArea.margins.bottom
            background: Rectangle { color: page.barColor }

            RowLayout {
                anchors.fill: parent
                spacing: 4

                ChromeButton {
                    text: "‹"
                    fontSize: 18
                    fgColor: page.fgColor
                    accentColor: page.accentColor
                    dense: page.compact
                    Layout.preferredWidth: page.compact ? 40 : 44
                    onPressed: {
                        page.chromeActivity()
                        pageRepeatTimer.dir = -1
                        page.previousPage()
                        pageRepeatTimer.start()
                    }
                    onPressedChanged: if (!pressed) pageRepeatTimer.stop()
                }
                ColumnLayout {
                    Layout.fillWidth: true
                    Layout.minimumWidth: 0
                    spacing: 0
                    Label {
                        readonly property bool hasBook: backEnd.chapterCount > 0
                        text: hasBook
                              ? (backEnd.currentChapter + 1) + "/" + backEnd.chapterCount
                                + " · " + page.currentPage + "/" + page.pageCount
                              : (page.compact ? "未打开" : "尚未打开书籍（可拖放 .epub 文件到此处）")
                        color: page.fgColor
                        opacity: 0.6
                        font.pixelSize: 11
                        elide: Text.ElideMiddle
                        Layout.fillWidth: true
                        Layout.minimumWidth: 0
                        horizontalAlignment: Text.AlignHCenter
                        verticalAlignment: Text.AlignVCenter
                    }
                    ProgressSlider {
                        Layout.fillWidth: true
                        Layout.preferredHeight: 14
                        value: page.readingProgress
                        accentColor: page.accentColor
                        onScrubStarted: {
                            page.scrubbing = true;
                            scrubTimer.stop();
                            page.chromeActivity();
                        }
                        onScrubMoved: (v) => {
                            page.scrubTarget = v;
                            if (!scrubTimer.running)
                                scrubTimer.start();
                        }
                        onSeek: (v) => {
                            page.seekTo(v);
                            page.chromeActivity();
                        }
                    }
                }
                ChromeButton {
                    text: "›"
                    fontSize: 18
                    fgColor: page.fgColor
                    accentColor: page.accentColor
                    dense: page.compact
                    Layout.preferredWidth: page.compact ? 40 : 44
                    onPressed: {
                        page.chromeActivity()
                        pageRepeatTimer.dir = 1
                        page.nextPage()
                        pageRepeatTimer.start()
                    }
                    onPressedChanged: if (!pressed) pageRepeatTimer.stop()
                }
            }
        }

        MouseArea {
            anchors.fill: parent
            hoverEnabled: true
            acceptedButtons: Qt.NoButton
            visible: !page.chromeVisible
            onPositionChanged: page.chromeActivity()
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
            if (page.scrubbing) {
                page.pageShift = 0;
                page.pageOpacity = 1;
            }
        }
        function onFileLoaded(title) {
            page.suppressRenditionPicker = false;
            page.forceActiveFocus();
            page.chromeActivity();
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
