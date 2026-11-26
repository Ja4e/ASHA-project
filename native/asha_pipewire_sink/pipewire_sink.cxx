#include "asha/Asha.hh"
#include "asha/BluetoothMonitor.hh"
#include "asha/Config.hh"
#include "asha/ControlServer.hh"
#include "asha/GattProfile.hh"

#include <glib-2.0/glib.h>
#include <glib-2.0/glib-unix.h>

#include <cassert>
#include <fstream>
#include <iostream>
#include <memory>

int Shutdown(void* ml)
{
   g_main_loop_quit((GMainLoop*)ml);
   return G_SOURCE_CONTINUE;
}




int main(int argc, char** argv)
{
   asha::Config::ReadArgs(argc, argv);

   setenv("G_MESSAGES_DEBUG", "all", false);

   g_info("Starting...");
   std::shared_ptr<GMainLoop> loop(g_main_loop_new(nullptr, true), g_main_loop_unref);
   guint quitter1 = g_unix_signal_add(SIGINT, Shutdown, loop.get());
   guint quitter2 = g_unix_signal_add(SIGTERM, Shutdown, loop.get());
   asha::Asha a;

   // Runtime control for the audio forwarding gate. The sink keeps running
   // even if the control socket could not be created. See
   // docs/forwarding_gate.md for the protocol and semantics.
   std::string control_path = asha::Config::ControlSocket();
   if (control_path == "none")
      control_path.clear();
   if (control_path.empty())
      control_path = asha::ControlServer::DefaultSocketPath();
   std::unique_ptr<asha::ControlServer> control_server;
   if (!control_path.empty())
   {
      // Asha outlives the control server (declared first), so the control
      // server only borrows it: the no-op deleter never owns it.
      std::shared_ptr<asha::StreamControl> streams(&a, [](asha::StreamControl*){});
      control_server.reset(new asha::ControlServer(a.Gate(), control_path, streams));
   }
   else
      g_info("XDG_RUNTIME_DIR is not set and no --control_socket was given; "
             "the control interface is disabled.");

   // Auto-reconnection logic can be "annoyingly persistent". Make it optional.
   std::unique_ptr<asha::GattProfile> profile;
   if (asha::Config::Reconnect())
      profile.reset(new asha::GattProfile);

   static size_t dropped = 0;
   static size_t failed = 0;
   static size_t silence = 0;
   static size_t gate_dropped = 0;

   guint stat_timer = g_timeout_add(1000, [](void* userdata)->gboolean {
      auto& a = *(asha::Asha*)userdata;
      if (a.HasDevice())
      {
         size_t new_dropped = a.RingDropped();
         size_t new_failed = a.FailedWrites();
         size_t new_silence = a.Silence();
         size_t new_gate_dropped = a.GateDropped();

         std::cout << "Ring Occupancy: " << a.Occupancy()
                  << " High: " << a.OccupancyHigh()
                  << " Ring Dropped: " << new_dropped - dropped
                  << " Total: " << new_dropped
                  << " Adapter Dropped: " << new_failed - failed
                  << " Total: " << new_failed
                  << " Silence: " << new_silence - silence
                  << " Total: " << new_silence
                  << " Gate: " << (a.ForwardingHeld() ? "HELD" : "OPEN")
                  << " Gate Dropped: " << new_gate_dropped - gate_dropped
                  << " Total: " << new_gate_dropped
                  << " Rssi: " << a.LeftRssi() << ", " << a.RightRssi()
                  << '\n';

         dropped = new_dropped;
         failed = new_failed;
         silence = new_silence;
         gate_dropped = new_gate_dropped;
      }
      return G_SOURCE_CONTINUE;
   }, &a);

   g_main_loop_run(loop.get());
   g_source_remove(stat_timer);
   g_source_remove(quitter1);
   g_source_remove(quitter2);

   g_info("Stopping...");
   return 0;
}
