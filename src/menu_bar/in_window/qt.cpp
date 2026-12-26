// The menu bar drawn with Qt (Widgets): a window that's nothing but a QMenuBar, which mps puts
// above the video (in_window/mod.rs). It's in the same library as the permission prompt.
//
// It reads the menu from `in`, a line of JSON whenever something changed, and writes what's chosen to
// `out`. What's there stays, and only what's different is changed, so an open menu stays open.

#include <QActionGroup>
#include <QApplication>
#include <QHash>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QKeySequence>
#include <QMenu>
#include <QMenuBar>
#include <QProxyStyle>
#include <QStyle>
#include <QStyleOptionMenuItem>
#include <QSocketNotifier>
#include <fcntl.h>
#include <unistd.h>

static int out_fd;
static QHash<int, QAction *> items;

// The system's style, but for how long the pointer is on an item before its menu opens: styles have it at
// a quarter of a second (Qt itself, Kvantum), which feels slow. Much less, and another item passed on the way
// into an open menu takes it away (Qt's own help for that, SH_Menu_SubMenuUniDirection, makes the others slow
// again). A style that opens them only by a click (-1) keeps that
struct Style : QProxyStyle {
    using QProxyStyle::QProxyStyle;
    int styleHint(StyleHint hint, const QStyleOption *option, const QWidget *widget, QStyleHintReturn *more) const override {
        int of_system = QProxyStyle::styleHint(hint, option, widget, more);
        return hint == SH_Menu_SubMenuPopupDelay ? qMin(of_system, 100) : of_system;
    }
};

// whether the style draws a section's title (a line with a label, QMenu::addSection): some, such as
// Kvantum's, draw only the line. Measured: a title makes it taller where it's drawn
static bool titles = true;

static bool style_draws_titles() {
    QMenu m;
    QStyleOptionMenuItem o;
    o.initFrom(&m);
    o.menuItemType = QStyleOptionMenuItem::Separator;
    o.fontMetrics = m.fontMetrics();
    int plain = m.style()->sizeFromContents(QStyle::CT_MenuItem, &o, QSize(0, 0), &m).height();
    o.text = "Title";
    int titled = m.style()->sizeFromContents(QStyle::CT_MenuItem, &o, QSize(o.fontMetrics.horizontalAdvance(o.text), o.fontMetrics.height()), &m).height();
    return titled > plain;
}

// an item that goes is known no more, nor is what's in its menu, however deep: Qt deletes those with it,
// and one of them may be back under its old number
static void forget(QAction *a) {
    items.remove(items.key(a));
    if (a->menu())
        for (QAction *b : a->menu()->actions())
            forget(b);
}

static void fill(QWidget *menu, const QJsonArray &list) {
    QList<QAction *> now;
    QActionGroup *group = nullptr;
    for (const QJsonValue &v : list) {
        QJsonObject o = v.toObject();
        int id = o["id"].toInt();
        bool heading = o["heading"].toBool();
        // (a heading is a section, as QMenu::addSection makes it; where the style leaves out the title,
        // a greyed item after a line, numbered minus its own)
        if (heading && !titles) {
            QAction *line = items.value(-id);
            if (!line) {
                items[-id] = line = new QAction(menu);
                line->setSeparator(true);
            }
            now.append(line);
        }
        QAction *a = items.value(id);
        if (!a) {
            items[id] = a = new QAction(menu);
            a->setSeparator(o["line"].toBool() || (heading && titles));
            if (o["menu"].toBool())
                a->setMenu(new QMenu(menu));
            else
                QObject::connect(a, &QAction::triggered, a, [id] {
                    QByteArray s = "click " + QByteArray::number(id) + "\n";
                    (void)!write(out_fd, s.constData(), s.size());
                });
        }
        QString text = o["label"].toString().replace('&', "&&");
        // (the key is only shown, behind a tab: mps's window is what hears it)
        QString key = o["key"].toString();
        if (!key.isEmpty())
            text += '\t' + QKeySequence::fromString(key, QKeySequence::PortableText).toString(QKeySequence::NativeText);
        if (a->text() != text)
            a->setText(text);
        a->setEnabled(o["enabled"].toBool() && !heading);
        bool radio = o["radio"].isBool();
        if (radio || o["checked"].isBool()) {
            a->setCheckable(true);
            if (radio && !a->actionGroup()) {
                if (!group)
                    for (QAction *b : menu->actions())
                        if (b->actionGroup())
                            group = b->actionGroup();
                if (!group) {
                    group = new QActionGroup(menu);
                    group->setExclusionPolicy(QActionGroup::ExclusionPolicy::ExclusiveOptional);
                }
                group->addAction(a);
            }
            a->setChecked(radio ? o["radio"].toBool() : o["checked"].toBool());
        }
        if (a->menu())
            fill(a->menu(), o["items"].toArray());
        now.append(a);
    }
    for (QAction *a : menu->actions())
        if (!now.contains(a)) {
            menu->removeAction(a);
            forget(a);
            if (a->menu())
                a->menu()->deleteLater();
            a->deleteLater();
        }
    // (what's in its place already isn't touched: taken out and put back, the item that's pointed at would be
    // forgotten, and its menu stay open)
    for (int i = 0; i < now.size(); i++)
        if (QAction *there = menu->actions().value(i); there != now[i])
            menu->insertAction(there, now[i]);
}

extern "C" int mps_bar_qt(int in, int out, int width) {
    static int argc = 1;
    static char name[] = "mps";
    static char *argv[] = {name, nullptr};
    out_fd = out;
    QApplication app(argc, argv);
    QApplication::setApplicationName("mps");
    QApplication::setDesktopFileName("mps");

    QApplication::setStyle(new Style(QApplication::style()->name()));
    titles = style_draws_titles();
    QMenuBar bar;
    bar.setNativeMenuBar(false);
    bar.setWindowFlag(Qt::FramelessWindowHint);

    fcntl(in, F_SETFL, O_NONBLOCK);
    QByteArray said;
    QSocketNotifier more(in, QSocketNotifier::Read);
    QObject::connect(&more, &QSocketNotifier::activated, &bar, [&] {
        char buf[4096];
        ssize_t n;
        while ((n = read(in, buf, sizeof buf)) > 0)
            said.append(buf, n);
        if (n == 0)
            return app.quit();
        int end = said.lastIndexOf('\n');
        if (end < 0)
            return;
        // (several at once: the last is how it is now)
        int from = said.lastIndexOf('\n', end - 1) + 1;
        QJsonDocument d = QJsonDocument::fromJson(said.mid(from, end - from));
        said.remove(0, end + 1);
        fill(&bar, d.object()["items"].toArray());
        if (!bar.isVisible()) {
            bar.resize(width, bar.sizeHint().height());
            bar.show();
        }
        bar.setFixedHeight(bar.sizeHint().height());
    });
    return app.exec();
}
