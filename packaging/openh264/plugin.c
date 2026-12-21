/* Decoder-only build of GStreamer's openh264 plugin (gst-plugins-bad, LGPL-2.1+). */
#include "config.h"
#include "gstopenh264elements.h"

static gboolean
plugin_init (GstPlugin * plugin)
{
  return GST_ELEMENT_REGISTER (openh264dec, plugin);
}

GST_PLUGIN_DEFINE (GST_VERSION_MAJOR, GST_VERSION_MINOR, openh264,
    "OpenH264 decoder plugin", plugin_init, VERSION, "LGPL", GST_PACKAGE_NAME,
    GST_PACKAGE_ORIGIN)
