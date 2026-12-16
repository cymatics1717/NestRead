#pragma once

#include <memory>

#include <QHash>
#include <QHttpServer>
#include <QImage>
#include <QList>
#include <QMutex>
#include <QObject>
#include <QSet>
#include <QStandardItemModel>
#include <QString>
#include <QStringList>
#include <QUrl>
#include <QVariantMap>

class EpubReader : public QObject
{
    Q_OBJECT
    Q_PROPERTY(QStandardItemModel *tocModel READ tocModel CONSTANT)
    Q_PROPERTY(QStandardItemModel *epubModel READ epubModel CONSTANT)
    Q_PROPERTY(QString bookTitle READ bookTitle NOTIFY bookTitleChanged)
    Q_PROPERTY(QString bookPath READ bookPath NOTIFY bookPathChanged)
    Q_PROPERTY(int currentChapter READ currentChapter NOTIFY currentChapterChanged)
    Q_PROPERTY(int chapterCount READ chapterCount NOTIFY chapterCountChanged)
    Q_PROPERTY(bool busy READ busy NOTIFY busyChanged)
    Q_PROPERTY(QString serverUrl READ serverUrl NOTIFY serverUrlChanged)
    Q_PROPERTY(QString baseUrl READ baseUrl NOTIFY baseUrlChanged)
    Q_PROPERTY(QStringList renditionTitles READ renditionTitles NOTIFY renditionsChanged)
    Q_PROPERTY(int currentRendition READ currentRendition NOTIFY currentRenditionChanged)
    // Number of EPUB files in the library model (for the empty-state hint;
    // QML cannot call rowCount() on QStandardItemModel).
    Q_PROPERTY(int libraryCount READ libraryCount NOTIFY libraryCountChanged)

public:
    explicit EpubReader(QObject *parent = nullptr);
    ~EpubReader() override;

    QStandardItemModel *tocModel() const { return m_tocModel; }
    QStandardItemModel *epubModel() const { return m_epubModel; }
    QString bookTitle() const { return m_title; }
    QString bookPath() const { return m_bookPath; }
    int currentChapter() const { return m_currentChapter; }
    int chapterCount() const { return m_spines.size(); }
    bool busy() const { return m_busy; }
    QString serverUrl() const { return m_serverUrl; }
    QString baseUrl() const { return m_baseUrl; }
    QStringList renditionTitles() const { return m_renditionTitles; }
    int currentRendition() const { return m_currentRendition; }
    int libraryCount() const { return m_libraryCount; }
    QString title() const { return m_title; }

    // True when `path` (file:// URL or plain path) is an existing file.
    Q_INVOKABLE bool fileExists(const QString &path) const;

    // Serves epub:// image requests from QTextDocument (in-app Text + the
    // pagination measurer) out of the in-memory zip entry table.
    QVariant imageResource(const QUrl &url);
    // Raw entry bytes for an epub:// URL (used by the QML network reply).
    QByteArray dataForUrl(const QUrl &url);

    // Plain data structures shared with the (thread-scoped) parsing helpers.
    struct TocEntry {
        QString title;
        QString link; // path relative to the book root, may contain "#fragment"
        QList<TocEntry> children;
    };
    struct RenditionInfo {
        QString title;
        QString opfRel;
    };
    struct ParsedBook {
        bool ok = false;
        QString error;
        QString sourcePath;
        // Whole-book bytes when the source cannot be reopened by path on
        // other threads (WebAssembly weblocalfile: blobs). Empty on
        // desktop/Android, where entries are read lazily from sourcePath.
        QByteArray sourceData;
        QHash<QString, QString> entries; // virtual path -> zip entry name
        QString title;
        QString version;
        QString tocRelDir; // directory of the nav/NCX file (legacy link resolution)
        QList<QString> spines; // virtual paths inside the zip
        QSet<QString> htmlPaths; // manifest xhtml/text-html entries
        QList<TocEntry> toc;
        QString tocSidebarHtml; // built on the parse thread (stub checks read entries)
        QList<RenditionInfo> renditions; // all container rootfiles
        int renditionIndex = 0; // selected rendition
    };
    struct LibraryEntry {
        QString name;
        QString path;
        bool isDir = false;
        QList<LibraryEntry> children;
    };
    struct SliceResult {
        QStringList pages;             // one screen-height HTML fragment per page
        QHash<QString, int> anchors;   // fragment id -> page index
    };

public slots:
    void parse_epub(const QString &fn);
    void openBook(const QString &path, int chapter);
    void loadFolder(const QString &dir, int depth = 2);
    void clearAll();
    void loadPageByToc(const QString &link);
    void loadPageByLink(const QString &link);
    void loadPageByIndex(int index);
    void forward();
    void backward();
    void aboutInfo();
    // Viewport metrics used to paginate long chapters into screen-sized pages.
    void setViewportMetrics(int widthPx, int heightPx, int fontPx);
    void openRendition(int index);

signals:
    void pageLoaded(const QString &data, const QString &bUrl, const QString &name);
    void pagesReady(const QStringList &pages, const QVariantMap &anchors, const QString &name);
    void fileLoaded(const QString &title);
    void folderLoaded();
    void about(const QString &info);
    void errorOccurred(const QString &message);
    void bookTitleChanged();
    void bookPathChanged();
    void currentChapterChanged();
    void chapterCountChanged();
    void busyChanged();
    void serverUrlChanged();
    void baseUrlChanged();
    void renditionsChanged();
    void currentRenditionChanged();
    void libraryCountChanged();

private:
    void initServer();
    void finishParse(const ParsedBook &book, quint64 generation, int chapter);
    void finishSlicing(const SliceResult &result, quint64 generation, const QString &rel);
    void applyBook(const ParsedBook &book, int startChapter);
    void applyLibrary(const QList<LibraryEntry> &entries);
    void loadPage(const QString &relPath);
    void startParse(const QString &source, const QString &opfRel, int chapter);
    void startSlicing();
    // Browser-preview only: inline a minimal <style> into served HTML;
    // baseDirRel (when non-empty) also emits <base> for root-aliased pages.
    QByteArray previewHtml(const QByteArray &data, const QString &baseDirRel,
                           const QString &prevRel, const QString &nextRel) const;
    // (Sidebar HTML is built by buildTocSidebarHtmlForBook() on the parse
    // thread and cached in ParsedBook::tocSidebarHtml.)
    QString buildLibraryPanelHtml();
    QByteArray readEntry(const QString &relPath);
    bool hasEntry(const QString &relPath) const;
    QHttpServerResponse servePath(const QUrl &url) const;
    void refreshBusy();
    void setCurrentChapter(int chapter);

    QStandardItemModel *m_tocModel = nullptr;
    QStandardItemModel *m_epubModel = nullptr;
    // Pointer so no QHttpServer (and its QWebSocketServer member) is
    // constructed where a listening server is impossible (WebAssembly).
    std::unique_ptr<QHttpServer> m_httpServer;

    QString m_bookSourcePath;          // .epub file on disk (zip is read lazily)
    QByteArray m_bookSourceData;       // in-memory book bytes (WebAssembly only)
    QHash<QString, QString> m_entries; // virtual path -> zip entry name
    QHash<QString, QByteArray> m_entryCache;
    QList<QString> m_entryCacheOrder; // LRU, oldest first
    qsizetype m_entryCacheBytes = 0;
    QHash<QString, QImage> m_imageCache; // decoded images for epub:// resources
    QList<QString> m_imageCacheOrder;
    qsizetype m_imageCacheBytes = 0;
    mutable QMutex m_storeMutex;
    QString m_baseUrl;     // epub:// URL of the current chapter directory
    QString m_bookPath;    // local path of the current .epub file
    QString m_title;
    QString m_tocRelDir;
    QString m_tocSidebarHtml; // cached sidebar markup for browser preview
    QString m_libraryPanelHtml; // cached library panel markup for browser preview
    QString m_currentRelDir;
    QString m_serverUrl;
    QList<QString> m_spines;
    QSet<QString> m_htmlPaths;
    QList<RenditionInfo> m_renditions;
    QStringList m_renditionTitles;
    int m_currentRendition = 0;
    QHash<QString, int> m_lookupIndex;
    int m_currentChapter = 0;
    bool m_busy = false;
    bool m_parseBusy = false;
    bool m_sliceBusy = false;
    bool m_folderBusy = false;
    quint64 m_bookGeneration = 0;
    quint64 m_folderGeneration = 0;
    quint64 m_appliedBooks = 0; // bumped only when a book is fully applied (browser refresh token)
    // Current chapter retained for (re-)pagination when viewport metrics change.
    QString m_currentChapterRel;
    int m_libraryCount = 0;
    QByteArray m_currentChapterHtml;
    int m_pageW = 0;
    int m_pageH = 0;
    int m_fontPx = 0;
    quint64 m_sliceGeneration = 0;
};
