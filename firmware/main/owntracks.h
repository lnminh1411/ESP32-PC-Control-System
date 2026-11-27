#pragma once
#include <stdbool.h>
#include <stdint.h>

void owntracksInit();
void owntracksStart();
bool owntracksEnabled();
bool owntracksValid();
bool owntracksReplay();        // the fix in use arrived OWNTRACKS_REPLAY_S or more after it was taken: never switch to away on it
// One settled fix, read whole: distance from home, accuracy, when taken, replay. False while there is none
bool owntracksSnapshot(double homeLat, double homeLon, double *km, uint32_t *acc, uint32_t *tst, bool *replay);
bool owntracksGetLocation(double *lat, double *lon, uint32_t *tst, uint32_t *acc);
uint32_t owntracksAgeSec();
double owntracksDistanceTo(double homeLat, double homeLon);
bool owntracksIsMerged(double homeLat, double homeLon);
void owntracksAskIfStale();   // weather loop: reportLocation to a phone that has not reported for a while
void owntracksAskNow();       // reportLocation now (any task)
