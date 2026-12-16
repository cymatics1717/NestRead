import QtQuick

// Thin, draggable reading-progress slider (Foliate's progress scale).
// Shows a local preview while dragging and emits seek() once on release.
Item {
    id: root
    property real value: 0
    property color accentColor: "#2f6b9a"
    property color trackColor: Qt.rgba(accentColor.r, accentColor.g, accentColor.b, 0.20)
    property real dragValue: 0
    readonly property real shown: dragArea.pressed
        ? dragValue
        : Math.min(1, Math.max(0, value))
    signal seek(real v)
    signal scrubStarted()
    signal scrubMoved(real v)
    implicitHeight: 14

    Rectangle {
        anchors.verticalCenter: parent.verticalCenter
        width: parent.width
        height: 3
        radius: 1.5
        color: root.trackColor
    }
    Rectangle {
        anchors.verticalCenter: parent.verticalCenter
        width: parent.width * root.shown
        height: 3
        radius: 1.5
        color: root.accentColor
    }
    Rectangle {
        visible: dragArea.containsMouse || dragArea.pressed
        anchors.verticalCenter: parent.verticalCenter
        x: Math.min(Math.max(parent.width * root.shown - 5, 0), Math.max(0, parent.width - 10))
        width: 10
        height: 10
        radius: 5
        color: root.accentColor
    }
    MouseArea {
        id: dragArea
        anchors.fill: parent
        hoverEnabled: true
        function clamped(x) {
            return width > 0 ? Math.min(1, Math.max(0, x / width)) : 0;
        }
        onPressed: (mouse) => {
            root.dragValue = clamped(mouse.x);
            root.scrubStarted();
            root.scrubMoved(root.dragValue);
        }
        onPositionChanged: (mouse) => {
            if (pressed) {
                root.dragValue = clamped(mouse.x);
                root.scrubMoved(root.dragValue);
            }
        }
        onReleased: root.seek(root.dragValue)
    }
}
