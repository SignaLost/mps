// The permission prompt drawn with Qt (Widgets), so it follows the desktop's Qt style.
// Built into mps as a small library that mps loads only when it asks, so mps itself
// doesn't need Qt to start (see prompt/mod.rs).
//
// A plain QDialog laid out here, rather than a QMessageBox, so its size and layout don't
// depend on QMessageBox's internals (which differ between Qt versions).

#include <QApplication>
#include <QCheckBox>
#include <QDialog>
#include <QFontDatabase>
#include <QFontMetrics>
#include <QHBoxLayout>
#include <QIcon>
#include <QLabel>
#include <QPushButton>
#include <QScreen>
#include <QSettings>
#include <QStandardPaths>
#include <QTimer>
#include <QWindow>
#include <QVBoxLayout>

// the fonts a window title may be drawn in: Qt's title font, KWin's own setting
// (kdeglobals [WM] activeFont) when there is one, and the normal font in bold
static QList<QFont> title_fonts(const QFont &normal) {
    QList<QFont> fonts{QFontDatabase::systemFont(QFontDatabase::TitleFont)};
    QString dir = QStandardPaths::writableLocation(QStandardPaths::GenericConfigLocation);
    QSettings kde(dir + "/kdeglobals", QSettings::IniFormat);
    // (the value has commas, so QSettings reads it as a list)
    QString wm = kde.value("WM/activeFont").toStringList().join(",");
    QFont f;
    if (!wm.isEmpty() && f.fromString(wm))
        fonts.append(f);
    QFont bold = normal;
    bold.setBold(true);
    fonts.append(bold);
    return fonts;
}

// `html` is built by mps from escaped text (prompt/mod.rs).
// returns 1 for yes, 2 for any (its button is there unless `any` is null), 0 for no (Escape or closing the dialog is
// no); *remember_out is 1 if the box was ticked. `belong` ties the dialog to mps's window (prompt/mod.rs: belong)
extern "C" int mps_prompt_qt(const char *title, const char *html, const char *remember, const char *yes, const char *any,
                             const char *no, int yes_delay_ms, int *remember_out, void (*belong)(void *display, void *surface, void *data), void *data) {
    static int argc = 1;
    static char name[] = "mps";
    static char *argv[] = {name, nullptr};
    QApplication app(argc, argv);
    QApplication::setApplicationName("mps");
    QApplication::setDesktopFileName("mps");

    // the warning sign is the window's icon (sent to the compositor by name; KWin 6.3 and
    // Qt 6.9 or newer show it in the title bar), not a picture beside the text
    QIcon icon = QIcon::fromTheme("dialog-warning");
    QApplication::setWindowIcon(icon);

    QDialog dlg;
    dlg.setWindowTitle(QString::fromUtf8(title));
    dlg.setWindowIcon(icon);

    auto *layout = new QVBoxLayout(&dlg);
    layout->setSpacing(20);
    auto *label = new QLabel(QString::fromUtf8(html));
    label->setTextFormat(Qt::RichText);
    label->setTextInteractionFlags(Qt::NoTextInteraction);
    label->setAlignment(Qt::AlignHCenter);
    // (the sentence wraps within the width the title needs)
    label->setWordWrap(true);
    layout->addWidget(label);

    auto *row = new QHBoxLayout;
    auto *check = new QCheckBox(QString::fromUtf8(remember));
    auto *y = new QPushButton(QString::fromUtf8(yes));
    auto *a = any ? new QPushButton(QString::fromUtf8(any)) : nullptr;
    auto *n = new QPushButton(QString::fromUtf8(no));
    row->addWidget(check);
    row->addStretch(1);
    row->addWidget(y);
    if (a)
        row->addWidget(a);
    row->addWidget(n);
    layout->addLayout(row);

    QObject::connect(n, &QPushButton::clicked, &dlg, [&dlg]() { dlg.done(0); });
    n->setDefault(true);
    n->setFocus();

    // neither yes can be pressed straight away: a click or key meant for the player when the
    // dialog appears doesn't land on it
    auto agree = [&dlg, yes_delay_ms](QPushButton *b, int result) {
        QObject::connect(b, &QPushButton::clicked, &dlg, [&dlg, result]() { dlg.done(result); });
        b->setAutoDefault(false);
        b->setEnabled(false);
        QTimer::singleShot(yes_delay_ms, b, [b]() { b->setEnabled(true); });
    };
    agree(y, 1);
    if (a)
        agree(a, 2);

    // as wide as the title in the title bar needs, and the sentence wraps within that. A
    // centred title has to clear the decoration's widest side (icon on one, buttons on
    // the other) on both sides, hence the generous allowance
    int title_width = 0;
    for (const QFont &f : title_fonts(label->font()))
        title_width = qMax(title_width, QFontMetrics(f).horizontalAdvance(QString::fromUtf8(title)));
    title_width += 280;
    // (at least room for the checkbox and buttons; never more than most of the screen)
    int width = qMax(title_width, row->sizeHint().width() + layout->contentsMargins().left() + layout->contentsMargins().right());
    if (QScreen *screen = QGuiApplication::primaryScreen())
        width = qMin(width, screen->availableGeometry().width() * 8 / 10);
    dlg.setFixedWidth(width);
    // (and only as tall as the wrapped sentence needs at that width)
    int h = dlg.layout()->hasHeightForWidth() ? dlg.layout()->totalHeightForWidth(width) : -1;
    if (h > 0)
        dlg.setFixedHeight(h);

    // (it has its Wayland surface once it's shown, and is on the screen only later. winId() is that surface in Qt 6.10 and
    // newer; before that it's a small number, and the dialog is then a window of its own)
    dlg.setModal(true);
    dlg.show();
    if (auto *way = app.nativeInterface<QNativeInterface::QWaylandApplication>())
        if (QWindow *w = dlg.windowHandle(); w && w->winId() > 0xffff)
            belong(way->display(), reinterpret_cast<void *>(w->winId()), data);
    int r = dlg.exec();
    *remember_out = check->isChecked() ? 1 : 0;
    return r == 1 || r == 2 ? r : 0;
}
