import QtQuick
import QtQuick.Controls

// Flat, Foliate-like tree list used by the TOC and library drawers:
// no zebra stripes or per-row borders, a soft rounded hover/selection fill
// and an accent-coloured disclosure chevron.
TreeView {
    id: treeView

    property int fontPixelSize: 16
    property int rowMinHeight: 36
    property color foreground: "#222222"
    property color highlightColor: "#2f6b9a"
    property bool dark: false
    // Wrap long entries over a few lines (TOC); library rows stay single-line.
    property bool wrapRows: false
    readonly property color hoverFill: Qt.rgba(highlightColor.r, highlightColor.g, highlightColor.b, 0.10)
    readonly property color currentFill: Qt.rgba(highlightColor.r, highlightColor.g, highlightColor.b, 0.16)

    signal itemSelected(display: string, path: string)
    signal itemHovered(display: string, path: string)

    alternatingRows: false
    selectionModel: ItemSelectionModel {
        id: selectModel
        model: treeView.model
    }

    delegate: Item {
        id: rowItem
        implicitWidth: treeView.width
        implicitHeight: Math.max(treeView.rowMinHeight, label.implicitHeight + 8)

        required property TreeView treeView
        required property bool isTreeNode
        required property bool expanded
        required property int hasChildren
        required property int depth
        required property int row
        required property int column
        required property bool current

        readonly property real indentation: 16
        readonly property real padding: 8
        readonly property bool showIndicator: isTreeNode && hasChildren > 0

        Rectangle {
            anchors.fill: parent
            anchors.margins: 2
            radius: 6
            color: rowItem.current ? treeView.currentFill
                 : hoverHandler.hovered ? treeView.hoverFill
                 : "transparent"
            Behavior on color { ColorAnimation { duration: 80 } }
        }

        HoverHandler {
            id: hoverHandler
            onHoveredChanged: {
                if (hovered) {
                    const idx = treeView.index(rowItem.row, 0);
                    treeView.itemHovered(idx.data(0) ?? "", idx.data(3) ?? "");
                }
            }
        }

        Label {
            id: indicator
            x: rowItem.padding + rowItem.depth * rowItem.indentation
            anchors.verticalCenter: parent.verticalCenter
            visible: rowItem.showIndicator
            text: "▶"
            font.pixelSize: Math.max(10, treeView.fontPixelSize - 4)
            color: treeView.highlightColor
            rotation: rowItem.expanded ? 90 : 0
            Behavior on rotation {
                NumberAnimation { duration: 100 }
            }
        }

        Label {
            id: label
            x: rowItem.padding + rowItem.depth * rowItem.indentation
               + (rowItem.showIndicator ? rowItem.indentation : 0)
            anchors.verticalCenter: parent.verticalCenter
            width: Math.max(0, rowItem.width - x - rowItem.padding)
            text: model.display ?? ""
            font.pixelSize: treeView.fontPixelSize
            color: treeView.foreground
            wrapMode: treeView.wrapRows ? Text.WordWrap : Text.NoWrap
            elide: Text.ElideRight
            maximumLineCount: treeView.wrapRows ? 3 : 1
        }

        // One tap handler for the whole row: the indicator zone only toggles
        // expansion, the rest selects the row and emits itemSelected().
        TapHandler {
            onTapped: (eventPoint) => {
                const idx = treeView.index(rowItem.row, 0);
                selectModel.setCurrentIndex(idx, ItemSelectionModel.NoUpdate);
                const onIndicator = rowItem.showIndicator
                    && eventPoint.position.x < rowItem.padding + (rowItem.depth + 1) * rowItem.indentation;
                if (onIndicator) {
                    treeView.toggleExpanded(rowItem.row);
                    return;
                }
                if (rowItem.hasChildren > 0)
                    treeView.toggleExpanded(rowItem.row);
                treeView.itemSelected(idx.data(0) ?? "", idx.data(3) ?? "");
            }
        }
    }
}
