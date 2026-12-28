# Written by Yagra (ADR-210 stage 14): oxidized's own vrp model, plus one filter.
#
# VRP prints the device's clock above a command's output. oxidized drops that line only when its
# fraction has exactly three digits, and a device also prints `14:06:09.18`: the line then stayed
# in the stored configuration, and made a version when it appeared and another when it went.
# This drops the line whatever its fraction. A line that is nothing but a clock reading is never
# configuration.
#
# `scripts/oxidized-script-test.sh` drives this in the pinned image.

require File.join(Oxidized::Config::MODEL_DIR, 'vrp.rb')

class VRP
  cmd :all do |cfg|
    cfg.gsub(/^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d(\.\d+)?[ \t]*([+-]\d\d:\d\d)?[ \t]*\r?(\n|\z)/, '')
  end
end
