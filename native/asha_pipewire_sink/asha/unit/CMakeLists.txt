macro(unit_test testname)
   add_executable("${testname}"
      "${testname}.cxx"
      ../Buffer.cxx
      ../BufferTimed.cxx
      ../Characteristic.cxx
      ../Config.cxx
      ../Device.cxx
      ../GVariantDump.cxx
      ../Properties.cxx
      ../Side.cxx
      ../RawHci.cxx
      ../../g722/g722_encode.c
   )

   target_link_libraries("${testname}"
      PkgConfig::GLIB
   )
   add_test(NAME "${testname}" COMMAND "${testname}")
endmacro(unit_test)


unit_test(test_Device)
unit_test(test_Gate)

# Concurrency/lifetime regressions (Task 8 adversarial review): callback
# slot semantics (self-clear, self-replacement, re-entrancy, clear races),
# PipeWire-thread marshalling (FIFO, exactly-once, drop-after-destroy,
# pre-loop window) and encoder (re)init vs in-flight frame serialization.
unit_test(test_Lifetime)

# The control server tests need the control server itself and do not use
# any of the asha protocol machinery.
add_executable(test_ControlServer
   test_ControlServer.cxx
   ../ControlServer.cxx
)
target_link_libraries(test_ControlServer PkgConfig::GLIB)
add_test(NAME test_ControlServer COMMAND test_ControlServer)

# RESTART re-entrancy regression (reviewer's reproduction): a real
# Device::Restart(), driven from a control-socket dispatch, must not
# deadlock the server's main loop. Uses the production Device, so it needs
# the same sources as the unit_test() macro plus the control server.
add_executable(test_RestartReentry
   repro_restart_reentry.cxx
   ../ControlServer.cxx
   ../Buffer.cxx
   ../BufferTimed.cxx
   ../Characteristic.cxx
   ../Config.cxx
   ../Device.cxx
   ../GVariantDump.cxx
   ../Properties.cxx
   ../Side.cxx
   ../RawHci.cxx
   ../../g722/g722_encode.c
)
target_link_libraries(test_RestartReentry PkgConfig::GLIB)
add_test(NAME test_RestartReentry COMMAND test_RestartReentry)
