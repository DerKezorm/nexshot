# Built from a staged root (packaging/stage.sh), not from source:
#   rpmbuild -bb --define "_root <root>" --define "_version 0.1.0" \
#            --define "flavor fedora|suse" packaging/rpm/nexshot.spec
Name:           nexshot
Version:        %{_version}
Release:        1%{?flavor:.%{flavor}}
Summary:        Region screenshots and recordings for Wayland
License:        GPL-3.0-or-later
URL:            https://github.com/DerKezorm/nexshot
ExclusiveArch:  x86_64
AutoReqProv:    no
Requires:       libxkbcommon.so.0()(64bit)
Requires:       fontconfig
Requires:       xdg-utils
Requires:       xdg-desktop-portal
# GStreamer by the elements nexshot uses, as both distributions name them.
Requires:       /usr/bin/gst-launch-1.0
Requires:       /usr/bin/gst-inspect-1.0
Requires:       gstreamer1(element-pipewiresrc)()(64bit)
Requires:       gstreamer1(element-videoconvert)()(64bit)
Requires:       gstreamer1(element-videocrop)()(64bit)
Requires:       gstreamer1(element-mp4mux)()(64bit)
Requires:       gstreamer1(element-h264parse)()(64bit)
# A software encoder that works on every machine; VA-API is used when present.
Requires:       (gstreamer1(element-x264enc)()(64bit) or gstreamer1(element-openh264enc)()(64bit))
Recommends:     (gstreamer1(element-fdkaacenc)()(64bit) or gstreamer1(element-avenc_aac)()(64bit))
%if "%{flavor}" == "suse"
Requires:       tesseract-ocr
Requires:       tesseract-ocr-traineddata-english
%else
Requires:       tesseract
Requires:       tesseract-langpack-eng
# Fedora's own libopenh264 is an empty stand-in; the working one comes from
# the Cisco repository, which Fedora Workstation has switched on.
Recommends:     openh264
%endif

%description
Press a key, drag over an area or click a window, and copy, save or record
it. Markup, text recognition, QR codes, videos with sound, scrolling
captures and pinned images; sharp at every scale.

%install
cp -a %{_root}/. %{buildroot}/

%files
%{_bindir}/nexshot
%{_datadir}/applications/io.github.derkezorm.nexshot.desktop
%config(noreplace) %{_sysconfdir}/xdg/autostart/io.github.derkezorm.nexshot.desktop
%{_datadir}/icons/hicolor/scalable/apps/io.github.derkezorm.nexshot.svg
%{_datadir}/metainfo/io.github.derkezorm.nexshot.metainfo.xml
%license %{_datadir}/licenses/nexshot/LICENSE
%license %{_datadir}/licenses/nexshot/THIRD-PARTY.md
%doc %{_datadir}/doc/nexshot/README.md
