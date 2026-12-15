# Desktop components

Bolt, its original artwork and this client are distributed under the MIT license in LICENSE. The included Linux engine has separate dependency notices in licenses/engine. The packaged Alpine minirootfs is a separate distribution with its own package database. See THIRD_PARTY.md for the build inputs and source locations.

This package uses unmodified PySide6 Essentials, Shiboken6 and Qt 6.12.1 libraries from the Qt for Python project, copyright The Qt Company Ltd. and contributors, under the GNU Lesser General Public License version 3. See licenses/LGPL-3.0-only.txt and licenses/GPL-3.0-only.txt. The shared libraries are separate files. You may replace them with compatible modified versions and reverse engineer this application to debug such modifications. The matching source trees are [Qt 6.12.1](https://download.qt.io/archive/qt/6.12/6.12.1/single/) and [Qt for Python 6.12.1](https://code.qt.io/cgit/pyside/pyside-setup.git/tree/?h=v6.12.1). See the [Qt attribution notices](https://doc.qt.io/qt-6/licenses-used-in-qt.html) for components in Qt.

The bundled Python interpreter uses the included Python Software Foundation license. The PyInstaller bootloader is covered by the PyInstaller license and its exception for bundled applications. See licenses/Python.txt and licenses/PyInstaller.txt.

Keep this directory and the notices together. Before redistributing builds, review the libraries included on the build host, supply the corresponding source and required notices for the distributed versions and follow applicable platform signing requirements.
